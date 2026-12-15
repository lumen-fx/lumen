//! `lumenc package --static` end to end: link an app into one executable from
//! a link kit, then run the executable it produced.
//!
//! The kit is the release asset a build leg publishes, so this suite needs one
//! to exist. `LUMEN_LINK_KIT_DIR` names it - the release workflow points the
//! variable at the kit it just packaged, and a local run points it at a kit
//! built the same way (see contributing/building-lumen.md). Without the
//! variable the linking tests say so and pass: the alternative is downloading
//! a kit from the release channel in the middle of a test run.
//!
//! The refusals need no kit at all. They are checked on every platform,
//! because what they are about is the shape of the request rather than
//! anything the link does.
//!
//! One kit is built here rather than published: a manifest naming a single
//! object file this test compiles with `cc`. It links no engine and the
//! executable it produces does nothing, which is the point - what it exercises
//! is the replay itself, on a machine with no release kit on it.

#![cfg(feature = "package")]

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;

use lumen_modules::link_kit::{
    Artifact, ArtifactKind, Driver, DriverKind, LinkArg, Manifest, SCHEMA_VERSION,
};

/// The kit to link from, or `None` when nothing named one.
fn kit_dir() -> Option<PathBuf> {
    let dir = PathBuf::from(std::env::var_os("LUMEN_LINK_KIT_DIR")?);
    dir.join("manifest.json").is_file().then_some(dir)
}

/// Print why a linking test did nothing, in the one place that decides it.
fn no_kit() -> bool {
    if kit_dir().is_some() {
        return false;
    }
    eprintln!(
        "skipping: set LUMEN_LINK_KIT_DIR to a link kit for this platform to exercise \
         `lumenc package --static`"
    );
    true
}

/// A scratch directory that removes itself when the test ends. A linked
/// executable is large, so a run that leaves them behind fills the temp
/// filesystem.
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

fn scratch(name: &str) -> Scratch {
    let dir = std::env::temp_dir().join(format!("lumenc_static_{name}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create scratch dir");
    Scratch(dir)
}

/// A script that only says it ran, for an app that declares no module.
const PLAIN: &str =
    "import \"lumen.cdl\";\n\nfn on_start() { print(\"alive\"); }\n\nfn main() {}\n";

/// A script that stores a value through the `storage` namespace, which is
/// what the `lumen-storage` module registers, and prints it back. The printed
/// value is the proof that the module was installed rather than merely linked.
const USES_STORAGE: &str = "import \"lumen.cdl\";\n\nfn on_start() {\n  print(\"alive\");\n  \
     storage::session_set_item(\"proof\", \"linked\");\n  \
     print(\"stored \" + string(storage::session_get_item(\"proof\")));\n}\n\nfn main() {}\n";

/// What [`USES_STORAGE`] prints once the module answered.
const STORED: &str = "stored linked";

/// A string only `lumen-storage` carries, from the descriptor it registers its
/// functions with (`std/storage/web/lumen-addon.toml`). Every module's objects
/// are on the link line whatever the app declared, and `--gc-sections` decides
/// which of them survive, so what tells the two executables apart is whether
/// the module's own data is in the file.
const STORAGE_MARKER: &str =
    "Store text under `key` in session storage; false when the browser refused it.";

/// Whether `exe` holds `marker`, false when there is no file to read.
fn carries(exe: &Path, marker: &str) -> bool {
    std::fs::read(exe)
        .map(|image| image.windows(marker.len()).any(|w| w == marker.as_bytes()))
        .unwrap_or(false)
}

/// A one-page app with one script.
fn write_app(dir: &Path, config: &str, script: &str) {
    std::fs::create_dir_all(dir.join("src")).expect("create src dir");
    std::fs::write(
        dir.join("src").join("main.lmn"),
        "<root>\n  <label id=\"greeting\" text=\"linked\"/>\n  \
         <script src=\"main.cdl\"/>\n</root>\n",
    )
    .expect("write markup");
    std::fs::write(dir.join("src").join("main.cdl"), script).expect("write script");
    std::fs::write(dir.join("lumen.toml"), config).expect("write config");
}

fn run_package(args: &[&str]) -> std::process::Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_lumenc"));
    command.arg("package").args(args);
    if let Some(kit) = kit_dir() {
        command.env("LUMEN_LINK_KIT_DIR", kit);
    }
    command.output().expect("run lumenc package")
}

fn exe_name(app: &str) -> String {
    if cfg!(target_os = "windows") {
        format!("{app}.exe")
    } else {
        app.to_string()
    }
}

/// Every file the package holds, one level deep, by name.
fn listing(out: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(out)
        .expect("read the package")
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// Package `app` statically and return the executable, failing the test with
/// whatever the command said if it did not.
fn link_app(app: &Path, out: &Path, name: &str) -> PathBuf {
    let result = run_package(&[
        app.to_str().expect("utf-8 path"),
        out.to_str().expect("utf-8 path"),
        "--name",
        name,
        "--static",
    ]);
    assert!(
        result.status.success(),
        "package --static failed: {}{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    let exe = out.join(exe_name(name));
    assert!(exe.is_file(), "no executable at {}", exe.display());
    exe
}

/// The whole point: one executable, with a declared module inside it, that
/// runs from a directory that is neither the app nor the package.
#[test]
fn a_static_package_is_one_executable_carrying_its_declared_module() {
    if no_kit() {
        return;
    }
    let root = scratch("declared");
    let app = root.join("demo");
    std::fs::create_dir_all(&app).expect("create app dir");
    write_app(
        &app,
        "[dependencies]\nlumen-storage = { bundled = true }\n",
        USES_STORAGE,
    );
    let out = root.join("out");

    let exe = link_app(&app, &out, "Demo");

    let names = listing(&out);
    assert!(
        !names.iter().any(|name| name.contains("liblumen")
            || name == "lumen.dll"
            || name.starts_with("libstd-")
            || name == "modules"),
        "a static package carries no library beside the executable: {names:?}"
    );
    assert!(names.contains(&"lumen.toml".to_string()), "{names:?}");
    // The executable carries the engine the kit was built from, and a kit
    // carries that engine's license text at its root, so the text travels.
    let kit = kit_dir().expect("checked above");
    for name in ["LICENSE", "NOTICE", "THIRD-PARTY-LICENSES"] {
        if kit.join(name).is_file() {
            assert!(names.contains(&name.to_string()), "no {name}: {names:?}");
        }
    }

    let run = Command::new(&exe)
        .args(["--headless", "--ticks", "3"])
        .current_dir(&*root)
        .output()
        .expect("start the linked app");
    let output = format!(
        "{}{}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    assert!(run.status.success(), "the linked app failed: {output}");
    assert!(output.contains("alive"), "the script did not run: {output}");
    assert!(
        !output.contains("skipped"),
        "the module was linked in, so nothing is skipped: {output}"
    );
    // The script read it back through the module's own namespace.
    assert!(
        output.contains(STORED),
        "the module's `storage` namespace did not answer: {output}"
    );
}

/// A candela program is compiled before the link, against what the declared
/// module registers, so an app whose script calls into the module packages,
/// links, and runs.
#[test]
fn a_candela_app_calling_its_declared_module_links_and_runs() {
    if no_kit() {
        return;
    }
    let root = scratch("candela");
    let app = root.join("demo");
    std::fs::create_dir_all(app.join("src")).expect("create app dir");
    std::fs::write(
        app.join("src").join("main.lmn"),
        "<root>\n  <label id=\"greeting\" text=\"linked\"/>\n  \
         <script src=\"main.cdl\"/>\n</root>\n",
    )
    .expect("write markup");
    std::fs::write(app.join("src").join("main.cdl"), USES_STORAGE).expect("write script");
    std::fs::write(
        app.join("lumen.toml"),
        "[dependencies]\nlumen-storage = { bundled = true }\n",
    )
    .expect("write config");
    let out = root.join("out");

    let exe = link_app(&app, &out, "Demo");

    let run = Command::new(&exe)
        .args(["--headless", "--ticks", "3"])
        .current_dir(&*root)
        .output()
        .expect("start the linked app");
    let output = format!(
        "{}{}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    assert!(run.status.success(), "the linked app failed: {output}");
    assert!(output.contains("alive"), "the script did not run: {output}");
    assert!(
        output.contains(STORED),
        "the module's `storage` namespace did not answer: {output}"
    );
}

/// An app that declares no module links without one, and the module it did
/// not declare is not in the file: the link dropped everything nothing asked
/// for.
#[test]
fn an_undeclared_module_is_left_out_of_the_executable() {
    if no_kit() {
        return;
    }
    let root = scratch("undeclared");
    let app = root.join("demo");
    std::fs::create_dir_all(&app).expect("create app dir");
    write_app(&app, "", PLAIN);
    let bare = link_app(&app, &root.join("bare"), "Bare");

    // The same app, declaring the module, linked from the same kit. The only
    // difference between the two lines is that module.
    write_app(
        &app,
        "[dependencies]\nlumen-storage = { bundled = true }\n",
        PLAIN,
    );
    let with_storage = link_app(&app, &root.join("with-storage"), "WithStorage");

    assert!(
        carries(&with_storage, STORAGE_MARKER),
        "the module the app declared is not in the executable"
    );
    assert!(
        !carries(&bare, STORAGE_MARKER),
        "the module the app did not declare is in the executable anyway"
    );

    let run = Command::new(&bare)
        .args(["--headless", "--ticks", "3"])
        .current_dir(&*root)
        .output()
        .expect("start the linked app");
    let output = format!(
        "{}{}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    assert!(run.status.success(), "the linked app failed: {output}");
    assert!(output.contains("alive"), "the script did not run: {output}");
}

/// Every request `--static` cannot answer, and what it says instead. None of
/// them reaches a link, so none of them needs a kit.
#[test]
fn the_requests_static_packaging_cannot_answer_are_refused() {
    let root = scratch("refusals");
    let app = root.join("demo");
    std::fs::create_dir_all(&app).expect("create app dir");

    let refusal = |config: &str, args: &[&str], answer: Option<&Path>, expect: &str| {
        write_app(&app, config, PLAIN);
        let out = root.join("out");
        let _ = std::fs::remove_dir_all(&out);
        let mut command = Command::new(env!("CARGO_BIN_EXE_lumenc"));
        command
            .arg("package")
            .arg(&app)
            .arg(&out)
            .arg("--static")
            .args(args)
            .env("LPM_BIN", common::lpm_stub());
        if let Some(answer) = answer {
            command.env("LPM_STUB_JSON", answer);
        }
        let result = command.output().expect("run lumenc package");
        let stderr = String::from_utf8_lossy(&result.stderr).into_owned();
        assert_eq!(result.status.code(), Some(2), "{stderr}");
        assert!(stderr.contains(expect), "expected {expect:?} in: {stderr}");
        assert!(!out.exists(), "nothing was written: {stderr}");
        stderr
    };
    // Where a runtime module read off disk can go instead: beside the
    // executable on the platforms with a shared engine, nowhere on Windows.
    let instead = if cfg!(windows) {
        "no Windows package"
    } else {
        "staged beside the executable"
    };

    // Only the modules the kit was built with can be linked in, and a
    // library that is not a portable plugin is a runtime module.
    let module = app.join("modules").join(host_library("shape-tools"));
    std::fs::create_dir_all(module.parent().expect("a parent")).expect("create modules dir");
    std::fs::write(&module, "module bytes").expect("write the stand-in library");
    let said = refusal(
        "[dependencies]\nshape-tools = { path = \"modules/shape-tools\" }\n",
        &[],
        None,
        "dependency 'shape-tools'",
    );
    assert!(said.contains(instead), "{said}");

    // A registry library is judged the same way once the registry answers.
    let package = root.join("pkg");
    std::fs::create_dir_all(&package).expect("create package dir");
    let file = host_library("markdown-widgets");
    std::fs::write(package.join(&file), "module bytes").expect("write the stand-in library");
    let answer = common::stub_answer(
        &root.join("lpm.json"),
        &common::lumen_package(
            "markdown-widgets",
            "1.2.0",
            host_target().0,
            &package,
            &file,
        ),
    );
    let said = refusal(
        "[dependencies]\nmarkdown-widgets = \"1.2\"\n",
        &[],
        Some(&answer),
        "dependency 'markdown-widgets'",
    );
    assert!(said.contains(instead), "{said}");

    // The link runs through the tools installed here.
    let other = if cfg!(target_os = "linux") {
        "macos-aarch64"
    } else {
        "linux-x86_64"
    };
    refusal("", &["--target", other], None, other);

    // An SDK app brings its own executable.
    write_app(&app, "[app]\nkind = \"rust\"\n", PLAIN);
    let out = root.join("out");
    let result = run_package(&[
        app.to_str().expect("utf-8 path"),
        out.to_str().expect("utf-8 path"),
        "--static",
    ]);
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert_eq!(result.status.code(), Some(2), "{stderr}");
    assert!(stderr.contains("Rust"), "{stderr}");
    assert!(stderr.contains("without --static"), "{stderr}");
}

/// The file name this machine spells library `name` with.
fn host_library(name: &str) -> String {
    if cfg!(windows) {
        format!("{name}.dll")
    } else if cfg!(target_os = "macos") {
        format!("lib{name}.dylib")
    } else {
        format!("lib{name}.so")
    }
}

/// This machine's platform, named the way the release assets are.
fn host_target() -> (&'static str, &'static str) {
    let aarch64 = cfg!(target_arch = "aarch64");
    if cfg!(target_os = "windows") {
        ("windows-x86_64", "x86_64-pc-windows-msvc")
    } else if cfg!(target_os = "macos") && aarch64 {
        ("macos-aarch64", "aarch64-apple-darwin")
    } else if cfg!(target_os = "macos") {
        ("macos-x86_64", "x86_64-apple-darwin")
    } else if aarch64 {
        ("linux-aarch64", "aarch64-unknown-linux-gnu")
    } else {
        ("linux-x86_64", "x86_64-unknown-linux-gnu")
    }
}

/// `lumenc package`, with the kit variable cleared: these tests say which kit
/// they mean, and the environment running them may name another.
fn package_with(args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_lumenc"));
    command.env_remove("LUMEN_LINK_KIT_DIR");
    command.arg("package").args(args).arg("--static");
    command
}

/// A directory a caller named is used as it is, so one that is not a kit is
/// answered rather than quietly fetched over.
#[test]
fn a_named_directory_that_is_not_a_kit_stops_the_package() {
    let root = scratch("not-a-kit");
    let app = root.join("demo");
    std::fs::create_dir_all(&app).expect("create app dir");
    write_app(&app, "", PLAIN);
    let empty = root.join("empty");
    std::fs::create_dir_all(&empty).expect("create the empty directory");
    let out = root.join("out");

    let result = package_with(&[
        app.to_str().expect("utf-8 path"),
        out.to_str().expect("utf-8 path"),
    ])
    .env("LUMEN_LINK_KIT_DIR", &empty)
    .output()
    .expect("run lumenc package");

    let stderr = String::from_utf8_lossy(&result.stderr).into_owned();
    assert_eq!(result.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("LUMEN_LINK_KIT_DIR"), "{stderr}");
    assert!(stderr.contains("manifest.json"), "{stderr}");
}

/// A kit and the lumenc that replays it come from one release, so a manifest
/// this build does not read is refused before a linker is started.
#[test]
fn a_kit_from_another_release_is_refused_before_anything_is_linked() {
    let root = scratch("other-schema");
    let app = root.join("demo");
    std::fs::create_dir_all(&app).expect("create app dir");
    write_app(&app, "", PLAIN);

    let kit = root.join("kit");
    std::fs::create_dir_all(&kit).expect("create the kit directory");
    let mut manifest = synthetic_manifest(Vec::new());
    manifest.schema = SCHEMA_VERSION + 1;
    write_manifest(&kit, &manifest);
    let out = root.join("out");

    // Found through the toolchain search rather than by name, which is the
    // order a machine with an installed kit takes.
    let result = package_with(&[
        app.to_str().expect("utf-8 path"),
        out.to_str().expect("utf-8 path"),
        "--lib-dir",
        kit.to_str().expect("utf-8 path"),
    ])
    .output()
    .expect("run lumenc package");

    let stderr = String::from_utf8_lossy(&result.stderr).into_owned();
    assert_eq!(result.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("schema"), "{stderr}");
}

/// The object a synthetic kit carries for the candela script host every
/// candela app implies: it defines the register symbol a replay asks the
/// linker for, and nothing else.
const SCRIPT_HOST_OBJECT: &str = "zz-script-host.o";

/// The manifest of a kit whose link line is `args`, plus the script host's
/// object ahead of the output, as a real kit carries it.
fn synthetic_manifest(mut args: Vec<LinkArg>) -> Manifest {
    let (target, triple) = host_target();
    if let Some(at) = args
        .iter()
        .position(|arg| matches!(arg, LinkArg::Lit { value } if value == "-o"))
    {
        args.insert(
            at,
            LinkArg::File {
                path: SCRIPT_HOST_OBJECT.to_string(),
                module: Some("lumen-candela".to_string()),
            },
        );
    }
    Manifest {
        schema: SCHEMA_VERSION,
        target: target.to_string(),
        rust_triple: triple.to_string(),
        rustc: "rustc 1.97.0".to_string(),
        lumen_version: "0.0.0".to_string(),
        driver: Driver {
            kind: DriverKind::Cc,
            flavor: if cfg!(target_os = "macos") {
                "darwin".to_string()
            } else {
                "gnu".to_string()
            },
            path: None,
            linker: None,
        },
        args,
        modules: vec![lumen_modules::link_kit::KitModule::new("lumen-candela")],
        capabilities: Vec::new(),
        artifact: Artifact {
            kind: ArtifactKind::Append,
        },
        build_id: None,
        artifact_format: Some(lumen_ir::artifact::FORMAT_VERSION),
        lto: false,
    }
}

/// Write `manifest` into `kit`, compiling the script host's object into the
/// stage when the line names it.
fn write_manifest(kit: &Path, manifest: &Manifest) {
    let names_host = manifest
        .args
        .iter()
        .any(|arg| matches!(arg, LinkArg::File { path, .. } if path == SCRIPT_HOST_OBJECT));
    if names_host {
        let source = kit.join("script-host.c");
        std::fs::write(
            &source,
            "void lumen_module_register_lumen_candela(void) {}\n",
        )
        .expect("write the C file");
        let stage = kit.join("stage");
        std::fs::create_dir_all(&stage).expect("create the stage directory");
        let compiled = Command::new("cc")
            .arg("-c")
            .arg(&source)
            .arg("-o")
            .arg(stage.join(SCRIPT_HOST_OBJECT))
            .status()
            .expect("run cc");
        assert!(
            compiled.success(),
            "cc did not compile the script host object"
        );
    }
    std::fs::write(
        kit.join("manifest.json"),
        serde_json::to_string(manifest).expect("the manifest encodes"),
    )
    .expect("write the manifest");
}

/// Whether there is a C compiler here to drive the link.
fn cc_present() -> bool {
    if Command::new("cc").arg("--version").output().is_ok() {
        return true;
    }
    eprintln!("skipping: no cc on this machine to replay a link kit through");
    false
}

/// The replay itself, against a kit built here: the recorded line runs, the
/// executable it names is written, and the app's artifact is inside it.
///
/// Unix only, because the driver is `cc`. The Windows kit is replayed through
/// the LLD it ships, and nothing here can produce one.
#[cfg(unix)]
#[test]
fn a_kit_links_the_app_into_the_executable_it_names() {
    if !cc_present() {
        return;
    }
    let root = scratch("replay");
    let app = root.join("demo");
    std::fs::create_dir_all(&app).expect("create app dir");
    write_app(&app, "", PLAIN);

    let kit = root.join("kit");
    let stage = kit.join("stage");
    std::fs::create_dir_all(&stage).expect("create the stage directory");
    let source = root.join("launcher.c");
    std::fs::write(&source, "int main(void) { return 0; }\n").expect("write the C file");
    let object = stage.join("aa-launcher.o");
    let compiled = Command::new("cc")
        .arg("-c")
        .arg(&source)
        .arg("-o")
        .arg(&object)
        .status()
        .expect("run cc");
    assert!(compiled.success(), "cc did not compile the object");

    write_manifest(
        &kit,
        &synthetic_manifest(vec![
            LinkArg::File {
                path: "aa-launcher.o".to_string(),
                module: None,
            },
            LinkArg::Lit {
                value: "-o".to_string(),
            },
            LinkArg::Out {
                prefix: String::new(),
            },
        ]),
    );

    let out = root.join("out");
    let result = package_with(&[
        app.to_str().expect("utf-8 path"),
        out.to_str().expect("utf-8 path"),
        "--name",
        "Replayed",
        "--lib-dir",
        kit.to_str().expect("utf-8 path"),
    ])
    .output()
    .expect("run lumenc package");
    let stdout = String::from_utf8_lossy(&result.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&result.stderr).into_owned();
    assert!(result.status.success(), "{stdout}{stderr}");
    assert!(stdout.contains("linked"), "{stdout}");

    let exe = out.join("Replayed");
    let image = std::fs::read(&exe).expect("the link wrote the executable");
    // The launcher reads the artifact off the end of its own file: the length
    // last, the magic before it, and the artifact before that.
    assert_eq!(&image[image.len() - 16..image.len() - 8], b"LMNAPACK");
    let mut len = [0u8; 8];
    len.copy_from_slice(&image[image.len() - 8..]);
    let len = u64::from_le_bytes(len) as usize;
    assert!(
        len > 0 && len + 16 < image.len(),
        "{len} of {}",
        image.len()
    );

    assert!(
        listing(&out).contains(&"lumen.toml".to_string()),
        "the app's own files travel beside the executable"
    );
    assert!(
        !out.join("Replayed.lmna-staging").exists(),
        "the artifact the link was handed is not left behind"
    );
    assert!(
        !out.join("Replayed.link-line").exists(),
        "the line the linker was handed is not left behind"
    );
    assert!(is_executable(&exe), "the executable is one");
}

/// Selection, against a kit built here: one object stands in for a module,
/// and it reaches the executable when the app declares the module and stays
/// out of it when the app does not.
#[cfg(unix)]
#[test]
fn a_declared_module_reaches_the_executable_and_an_undeclared_one_does_not() {
    if !cc_present() {
        return;
    }
    let root = scratch("selection");
    let kit = root.join("kit");
    let stage = kit.join("stage");
    std::fs::create_dir_all(&stage).expect("create the stage directory");

    // The symbol a module's rlib is pulled in by. Its own object is what a
    // replay adds or drops.
    let symbol = "lumen_module_register_lumen_storage";
    let object = |name: &str, body: &str| {
        let source = root.join(format!("{name}.c"));
        std::fs::write(&source, body).expect("write the C file");
        let object = stage.join(format!("{name}.o"));
        let compiled = Command::new("cc")
            .arg("-c")
            .arg(&source)
            .arg("-o")
            .arg(&object)
            .status()
            .expect("run cc");
        assert!(compiled.success(), "cc did not compile {name}");
    };
    object("aa-launcher", "int main(void) { return 0; }\n");
    object("bb-module", &format!("void {symbol}(void) {{}}\n"));

    let mut manifest = synthetic_manifest(vec![
        LinkArg::File {
            path: "aa-launcher.o".to_string(),
            module: None,
        },
        LinkArg::File {
            path: "bb-module.o".to_string(),
            module: Some("lumen-storage".to_string()),
        },
        LinkArg::Lit {
            value: "-o".to_string(),
        },
        LinkArg::Out {
            prefix: String::new(),
        },
    ]);
    manifest
        .modules
        .push(lumen_modules::link_kit::KitModule::new("lumen-storage"));
    write_manifest(&kit, &manifest);

    let app = root.join("demo");
    std::fs::create_dir_all(&app).expect("create app dir");
    let link = |config: &str, name: &str| {
        write_app(&app, config, PLAIN);
        let out = root.join(name);
        let result = package_with(&[
            app.to_str().expect("utf-8 path"),
            out.to_str().expect("utf-8 path"),
            "--name",
            name,
            "--lib-dir",
            kit.to_str().expect("utf-8 path"),
        ])
        .output()
        .expect("run lumenc package");
        assert!(
            result.status.success(),
            "{}{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        (
            String::from_utf8_lossy(&result.stdout).into_owned(),
            carries(&out.join(name), symbol),
        )
    };

    let (said, carries) = link(
        "[dependencies]\nlumen-storage = { bundled = true }\n",
        "Declared",
    );
    assert!(
        said.contains("2 modules compiled in: lumen-storage, lumen-candela"),
        "{said}"
    );
    assert!(carries, "the declared module's object is in the executable");

    let (said, carries) = link("", "Bare");
    assert!(
        said.contains("1 module compiled in: lumen-candela"),
        "only the script host is: {said}"
    );
    assert!(
        !carries,
        "an app that declared nothing links neither the object nor the symbol"
    );
}

/// What `--static` does not link still ships: a candela package compiles
/// into the app's artifact, and a portable plugin stages into `modules/`
/// beside the executable, since it loads into a static host too. Neither is
/// asked of the kit, whose line here holds no module at all.
#[cfg(unix)]
#[test]
fn a_candela_package_and_a_portable_plugin_travel_with_a_static_package() {
    if !cc_present() {
        return;
    }
    let root = scratch("beside");
    let kit = root.join("kit");
    let stage = kit.join("stage");
    std::fs::create_dir_all(&stage).expect("create the stage directory");
    let launcher = root.join("launcher.c");
    std::fs::write(&launcher, "int main(void) { return 0; }\n").expect("write the C file");
    let compiled = Command::new("cc")
        .arg("-c")
        .arg(&launcher)
        .arg("-o")
        .arg(stage.join("aa-launcher.o"))
        .status()
        .expect("run cc");
    assert!(compiled.success(), "cc did not compile the launcher");
    write_manifest(
        &kit,
        &synthetic_manifest(vec![
            LinkArg::File {
                path: "aa-launcher.o".to_string(),
                module: None,
            },
            LinkArg::Lit {
                value: "-o".to_string(),
            },
            LinkArg::Out {
                prefix: String::new(),
            },
        ]),
    );

    let app = root.join("demo");
    std::fs::create_dir_all(app.join("src")).expect("create src dir");
    std::fs::write(
        app.join("src").join("main.lmn"),
        "<root><label>hi</label><script src=\"main.cdl\"/></root>\n",
    )
    .expect("write markup");
    std::fs::write(
        app.join("src").join("main.cdl"),
        "import \"strutil\";\n\nfn main() {\n    let n = strutil::twice(3);\n}\n",
    )
    .expect("write script");
    std::fs::write(
        app.join("lumen.toml"),
        "[dependencies]\nstrutil = \"0.1\"\n\
         demo-plugin = { path = \"plugins/demo-plugin\" }\n",
    )
    .expect("write config");

    // A real shared library exporting the portable entry, so what tells it
    // apart is the export table the platform's own linker wrote.
    let plugins = app.join("plugins");
    std::fs::create_dir_all(&plugins).expect("create plugins dir");
    // The descriptor every dependency ships beside its library.
    std::fs::write(plugins.join("lumen-module.toml"), "[module]\ntags = []\n")
        .expect("write the module descriptor");
    let plugin_source = root.join("plugin.c");
    std::fs::write(&plugin_source, "void lumen_plugin_v1(void) {}\n").expect("write the C file");
    let plugin = plugins.join(host_library("demo-plugin"));
    let built = Command::new("cc")
        .arg("-shared")
        .arg("-fPIC")
        .arg(&plugin_source)
        .arg("-o")
        .arg(&plugin)
        .status()
        .expect("run cc");
    assert!(built.success(), "cc did not build the plugin");

    let package = root.join("pkg").join("strutil");
    std::fs::create_dir_all(&package).expect("create package dir");
    std::fs::write(
        package.join("candela.toml"),
        "[package]\nname = \"strutil\"\nversion = \"0.1.0\"\nentry = \"strutil.cdl\"\n",
    )
    .expect("write the package manifest");
    std::fs::write(
        package.join("strutil.cdl"),
        "fn twice(n: int) -> int {\n    return n * 2;\n}\n",
    )
    .expect("write the package source");
    let answer = common::stub_answer(
        &root.join("lpm.json"),
        &format!(
            "{{\"name\":\"strutil\",\"version\":\"0.1.0\",\"platform\":\"candela\",\
             \"target\":\"any\",\"dir\":{},\"files\":[\"candela.toml\",\"strutil.cdl\"]}}",
            serde_json::to_string(&package.display().to_string()).expect("a path encodes"),
        ),
    );

    let out = root.join("out");
    let result = package_with(&[
        app.to_str().expect("utf-8 path"),
        out.to_str().expect("utf-8 path"),
        "--name",
        "Beside",
        "--lib-dir",
        kit.to_str().expect("utf-8 path"),
    ])
    .env("LPM_BIN", common::lpm_stub())
    .env("LPM_STUB_JSON", &answer)
    .output()
    .expect("run lumenc package");
    let stdout = String::from_utf8_lossy(&result.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&result.stderr).into_owned();
    assert!(result.status.success(), "{stdout}{stderr}");
    assert!(stdout.contains("1 plugin beside it"), "{stdout}");
    // The script host is the one module compiled in; the package travels
    // beside the executable.
    assert!(
        stdout.contains("1 module compiled in: lumen-candela"),
        "{stdout}"
    );
    assert!(
        out.join("Beside").is_file(),
        "the link wrote the executable"
    );
    assert_eq!(
        std::fs::read(out.join("modules").join(host_library("demo-plugin")))
            .expect("the plugin staged"),
        std::fs::read(&plugin).expect("the plugin built")
    );
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;

    std::fs::metadata(path)
        .expect("stat the executable")
        .permissions()
        .mode()
        & 0o111
        != 0
}

/// The capabilities inside a static executable are the app's own: one the
/// app's script uses is pulled in by its register symbol, one the app never
/// mentions is left in its archive, and `[capabilities]` settles either way.
/// A name the kit does not carry is refused before anything is linked.
///
/// The capability sits in an archive because that is what makes a link lazy
/// about it: an object named outright is always linked, an archive member
/// only when a symbol asks for it.
#[cfg(unix)]
#[test]
fn a_capability_reaches_the_executable_when_the_app_uses_or_asks_for_it() {
    if !cc_present() {
        return;
    }
    let root = scratch("capabilities");
    let kit = root.join("kit");
    let stage = kit.join("stage");
    std::fs::create_dir_all(&stage).expect("create the stage directory");

    let symbol = "lumen_capability_register_os_tray";
    let compile = |name: &str, body: &str| -> PathBuf {
        let source = root.join(format!("{name}.c"));
        std::fs::write(&source, body).expect("write the C file");
        let object = stage.join(format!("{name}.o"));
        let compiled = Command::new("cc")
            .arg("-c")
            .arg(&source)
            .arg("-o")
            .arg(&object)
            .status()
            .expect("run cc");
        assert!(compiled.success(), "cc did not compile {name}");
        object
    };
    compile("aa-launcher", "int main(void) { return 0; }\n");
    let object = compile("bb-capability", &format!("void {symbol}(void) {{}}\n"));
    let archive = stage.join("bb-libcapability.a");
    let archived = Command::new("ar")
        .arg("rcs")
        .arg(&archive)
        .arg(&object)
        .status()
        .expect("run ar");
    assert!(archived.success(), "ar did not write the archive");
    std::fs::remove_file(&object).expect("only the archive stays");

    let mut manifest = synthetic_manifest(vec![
        LinkArg::File {
            path: "aa-launcher.o".to_string(),
            module: None,
        },
        LinkArg::File {
            path: "bb-libcapability.a".to_string(),
            module: None,
        },
        LinkArg::Lit {
            value: "-o".to_string(),
        },
        LinkArg::Out {
            prefix: String::new(),
        },
    ]);
    manifest.capabilities = vec![lumen_modules::link_kit::KitCapability {
        name: "os-tray".to_string(),
        register_symbol: symbol.to_string(),
        select: lumen_modules::link_kit::KitSelect::OnUse(vec!["tray_icon".to_string()]),
    }];
    write_manifest(&kit, &manifest);

    let app = root.join("demo");
    std::fs::create_dir_all(&app).expect("create app dir");
    let link = |config: &str, script: &str, name: &str| {
        write_app(&app, config, script);
        let out = root.join(name);
        let result = package_with(&[
            app.to_str().expect("utf-8 path"),
            out.to_str().expect("utf-8 path"),
            "--name",
            name,
            "--lib-dir",
            kit.to_str().expect("utf-8 path"),
        ])
        .output()
        .expect("run lumenc package");
        let stdout = String::from_utf8_lossy(&result.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&result.stderr).into_owned();
        (
            result.status.code(),
            stdout,
            stderr,
            carries(&out.join(name), symbol),
        )
    };

    let (code, stdout, stderr, carries) = link("", PLAIN, "plain");
    assert_eq!(code, Some(0), "{stderr}");
    assert!(
        !carries,
        "an app that never mentions the tray carries none of it: {stdout}"
    );
    assert!(!stdout.contains("os-tray"), "{stdout}");

    let uses = "import \"lumen.cdl\";\n\nfn on_start() { lumen::tray_icon(\"app\", \"icon.png\", \"\"); }\n\nfn main() {}\n";
    let (code, stdout, stderr, carries) = link("", uses, "uses");
    assert_eq!(code, Some(0), "{stderr}");
    assert!(
        carries,
        "the script's tray call pulls the capability in: {stdout}{stderr}"
    );
    assert!(
        stdout.contains("1 capability compiled in: os-tray"),
        "{stdout}"
    );

    let (code, _, stderr, carries) = link("[capabilities]\nos-tray = false\n", uses, "refused");
    assert_eq!(code, Some(0), "{stderr}");
    assert!(!carries, "the table wins over the script");

    let (code, stdout, stderr, carries) = link("[capabilities]\nos-tray = true\n", PLAIN, "asked");
    assert_eq!(code, Some(0), "{stderr}");
    assert!(carries, "the table wins over the scan: {stdout}");

    let (code, _, stderr, _) = link("[capabilities]\nos-trey = true\n", PLAIN, "unknown");
    assert_eq!(code, Some(1), "{stderr}");
    assert!(stderr.contains("'os-trey'"), "{stderr}");
    assert!(stderr.contains("os-tray"), "{stderr}");
}

/// Two interchangeable capabilities keyed on one `lumen.toml` value, the
/// shape the render backends take: the value links one, `auto` (and an
/// absent key, which reads as `auto`) links both, and `[capabilities]` still
/// settles either one outright.
#[cfg(unix)]
#[test]
fn a_config_value_links_the_capabilities_it_selects() {
    if !cc_present() {
        return;
    }
    let root = scratch("config-capabilities");
    let kit = root.join("kit");
    let stage = kit.join("stage");
    std::fs::create_dir_all(&stage).expect("create the stage directory");

    let gpu = "lumen_capability_register_render_gpu";
    let cpu = "lumen_capability_register_render_cpu";
    let compile = |name: &str, body: &str| -> PathBuf {
        let source = root.join(format!("{name}.c"));
        std::fs::write(&source, body).expect("write the C file");
        let object = stage.join(format!("{name}.o"));
        let compiled = Command::new("cc")
            .arg("-c")
            .arg(&source)
            .arg("-o")
            .arg(&object)
            .status()
            .expect("run cc");
        assert!(compiled.success(), "cc did not compile {name}");
        object
    };
    let archive = |name: &str, symbol: &str| {
        let object = compile(name, &format!("void {symbol}(void) {{}}\n"));
        let archived = Command::new("ar")
            .arg("rcs")
            .arg(stage.join(format!("{name}.a")))
            .arg(&object)
            .status()
            .expect("run ar");
        assert!(archived.success(), "ar did not write the archive");
        std::fs::remove_file(&object).expect("only the archive stays");
    };
    compile("aa-launcher", "int main(void) { return 0; }\n");
    archive("bb-gpu", gpu);
    archive("cc-cpu", cpu);

    let file = |path: &str| LinkArg::File {
        path: path.to_string(),
        module: None,
    };
    let mut manifest = synthetic_manifest(vec![
        file("aa-launcher.o"),
        file("bb-gpu.a"),
        file("cc-cpu.a"),
        LinkArg::Lit {
            value: "-o".to_string(),
        },
        LinkArg::Out {
            prefix: String::new(),
        },
    ]);
    let on_config = |any_of: &[&str]| lumen_modules::link_kit::KitSelect::OnConfig {
        key: "render.backend".to_string(),
        any_of: any_of.iter().map(|v| v.to_string()).collect(),
        default: "auto".to_string(),
    };
    manifest.capabilities = vec![
        lumen_modules::link_kit::KitCapability {
            name: "render-gpu".to_string(),
            register_symbol: gpu.to_string(),
            select: on_config(&["gpu", "auto"]),
        },
        lumen_modules::link_kit::KitCapability {
            name: "render-cpu".to_string(),
            register_symbol: cpu.to_string(),
            select: on_config(&["cpu", "auto"]),
        },
    ];
    write_manifest(&kit, &manifest);

    let app = root.join("demo");
    std::fs::create_dir_all(&app).expect("create app dir");
    let link = |config: &str, name: &str| {
        write_app(&app, config, PLAIN);
        let out = root.join(name);
        let result = package_with(&[
            app.to_str().expect("utf-8 path"),
            out.to_str().expect("utf-8 path"),
            "--name",
            name,
            "--lib-dir",
            kit.to_str().expect("utf-8 path"),
        ])
        .output()
        .expect("run lumenc package");
        let stderr = String::from_utf8_lossy(&result.stderr).into_owned();
        assert_eq!(result.status.code(), Some(0), "{name}: {stderr}");
        let exe = out.join(name);
        (carries(&exe, gpu), carries(&exe, cpu))
    };

    assert_eq!(
        link("[render]\nbackend = \"cpu\"\n", "cpu"),
        (false, true),
        "a cpu app links no GPU backend"
    );
    assert_eq!(
        link("[render]\nbackend = \"gpu\"\n", "gpu"),
        (true, false),
        "a gpu app links no CPU backend"
    );
    assert_eq!(link("", "default"), (true, true), "auto is the default");
    assert_eq!(
        link(
            "[render]\nbackend = \"auto\"\n\n[capabilities]\nrender-gpu = false\n",
            "trimmed"
        ),
        (false, true),
        "the table wins over the config rule"
    );
}
