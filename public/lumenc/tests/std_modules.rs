//! The first-party modules under `std/`, as a build finds their web halves.
//!
//! What the web halves do in a page is `.github/scripts/web-addons-smoke.py`'s
//! subject, run against `web/tests/fixtures/std-modules`; what the desktop
//! halves do is each crate's own tests. This checks what a build reads off
//! disk: every web half's descriptor, where `bundled = true` finds a module's
//! root, that a web build takes web halves where every other build reads only
//! their descriptors, that a desktop compile declares what the descriptors
//! declare and binds against the real modules, and that it declares what a
//! module with no web half registers.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

use lumen_modules::Target;
use lumen_modules::addon::{read_web_half, web_half};
use lumenc::addons::{bundled_module, target_deps};

const APP: &str = "web/tests/fixtures/std-modules";

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("public/lumenc sits two levels under the repository")
        .to_path_buf()
}

/// The directories directly under `dir`.
fn subdirs(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir)
        .expect("the directory is readable")
        .map(|entry| entry.expect("a readable directory entry").path())
        .filter(|path| path.is_dir())
        .collect()
}

/// Every module under `std/`, by package name, with its root: each crate
/// that depends on `lumen-module`, the ones nested in another module's
/// directory (`std/candela/dev`) included.
fn modules() -> Vec<(String, PathBuf)> {
    let mut found: Vec<(String, PathBuf)> = subdirs(&repo().join("std"))
        .into_iter()
        .flat_map(|dir| {
            let nested = subdirs(&dir);
            std::iter::once(dir).chain(nested)
        })
        .filter(|path| path.join("Cargo.toml").is_file())
        .filter_map(|path| {
            let manifest: toml::Table = toml::from_str(
                &std::fs::read_to_string(path.join("Cargo.toml")).expect("Cargo.toml reads"),
            )
            .expect("Cargo.toml parses");
            manifest.get("dependencies")?.get("lumen-module")?;
            let name = manifest["package"]["name"]
                .as_str()
                .expect("a package name")
                .to_string();
            Some((name, path))
        })
        .collect();
    found.sort();
    found
}

#[test]
fn every_web_half_reads_and_names_its_own_namespace() {
    let mut namespaces = BTreeSet::new();
    let mut tags = BTreeSet::new();
    let mut with_web_half = 0;
    for (name, root) in modules() {
        assert!(
            name.starts_with("lumen-"),
            "{name}: a first-party module's name starts with lumen-"
        );
        if web_half(&root).is_none() {
            continue;
        }
        with_web_half += 1;
        let package = read_web_half(&name, &root).unwrap_or_else(|e| panic!("{e}"));
        assert!(
            namespaces.insert(package.addon.namespace.clone()),
            "{name}: namespace `{}` is taken by another module",
            package.addon.namespace
        );
        for element in &package.addon.elements {
            assert!(
                tags.insert(element.tag.clone()),
                "{name}: <{}> is answered for twice",
                element.tag
            );
        }
        // Every event an async function answers with follows one scheme:
        // `on_<namespace>_<function>`.
        for function in &package.addon.functions {
            if let Some(event) = &function.event {
                assert_eq!(
                    event,
                    &format!("on_{}_{}", package.addon.namespace, function.name),
                    "{name}: {}",
                    function.name
                );
            }
        }
    }
    assert!(with_web_half > 0, "some module under std/ has a web half");
}

#[test]
fn a_bundled_declaration_finds_the_checkout_crate() {
    for (name, root) in modules() {
        let found = bundled_module(&name, None).unwrap_or_else(|| panic!("{name} is not found"));
        assert_eq!(
            found.canonicalize().expect("the found root exists"),
            root.canonicalize().expect("the crate exists"),
            "{name}"
        );
    }
    assert!(bundled_module("lumen-no-such-module", None).is_none());
}

#[test]
fn an_installed_toolchain_s_modules_directory_answers_first() {
    let scratch =
        std::env::temp_dir().join(format!("lumen-std-modules-lib-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);
    let root = scratch.join("modules").join("lumen-storage");
    std::fs::create_dir_all(root.join("web")).expect("create the module root");
    assert_eq!(bundled_module("lumen-storage", Some(&scratch)), Some(root));
    let _ = std::fs::remove_dir_all(&scratch);
}

#[test]
fn a_web_build_takes_every_web_half_and_a_desktop_build_their_descriptors() {
    let app = repo().join(APP);

    let web = target_deps(&app, Target::Web, None).expect("the web build resolves");
    let names: BTreeSet<&str> = web.packages.iter().map(|p| p.addon.name.as_str()).collect();
    for name in [
        "lumen-browser",
        "lumen-canvas",
        "lumen-commands",
        "lumen-cookie",
        "lumen-dock",
        "lumen-js",
        "lumen-storage",
        "lumen-svg",
        "lumen-websocket",
    ] {
        assert!(names.contains(name), "the web build takes {name}");
    }
    let js = web
        .packages
        .iter()
        .find(|p| p.addon.name == "lumen-js")
        .expect("lumen-js");
    assert!(js.dir.ends_with("js/web"), "{}", js.dir.display());
    assert_eq!(
        js.config
            .get("allow")
            .and_then(|v| v.as_array())
            .map(Vec::len),
        Some(1),
        "the dependency's config table travels with the web half"
    );

    let desktop = target_deps(&app, Target::Desktop, None).expect("the desktop build resolves");
    assert!(
        desktop.packages.is_empty(),
        "a desktop build ships no web half's files"
    );
    assert_eq!(
        desktop.compile.addons, web.compile.addons,
        "a desktop compile declares what the descriptors declare, as a web compile does"
    );
}

#[test]
fn a_site_carries_the_config_and_writes_the_canvas_as_a_canvas() {
    let scratch = std::env::temp_dir().join(format!("lumen-std-modules-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);
    let lib = scratch.join("lib");
    std::fs::create_dir_all(&lib).expect("create the runtime directory");
    // An empty module carrying the section that says which artifact format
    // it reads, which `lumenc web` checks before writing a site.
    let mut wasm = b"\0asm\x01\0\0\0".to_vec();
    wasm.extend(lumen_ir::format_marker::wasm_section(
        lumen_ir::artifact::FORMAT_VERSION,
    ));
    std::fs::write(lib.join("lumen-web.wasm"), wasm).expect("write the wasm stub");
    std::fs::write(lib.join("lumen-web.js"), b"export function boot() {}\n")
        .expect("write the module stub");
    let site = scratch.join("site");
    let output = Command::new(env!("CARGO_BIN_EXE_lumenc"))
        .arg("web")
        .arg(repo().join(APP))
        .arg("--out")
        .arg(&site)
        .arg("--lib-dir")
        .arg(&lib)
        .output()
        .expect("running lumenc web");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let manifest: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(site.join("lumen.web.json")).expect("the manifest"),
    )
    .expect("the manifest parses");
    let js = manifest["addons"]
        .as_array()
        .expect("addons")
        .iter()
        .find(|a| a["name"] == "lumen-js")
        .expect("lumen-js is in the manifest");
    assert_eq!(js["config"], r#"{"allow":["data:"]}"#);
    let websocket = manifest["addons"]
        .as_array()
        .expect("addons")
        .iter()
        .find(|a| a["name"] == "lumen-websocket")
        .expect("lumen-websocket is in the manifest");
    assert!(websocket.get("config").is_none(), "no config, no key");
    assert_eq!(manifest["foreign"]["canvas"]["html"], "canvas");

    let page = std::fs::read_to_string(site.join("index.html")).expect("the page");
    assert!(
        page.contains(r#"id="paint" data-lm="#) && page.contains(r#"data-lm-foreign="canvas""#),
        "{page}"
    );
    let _ = std::fs::remove_dir_all(&scratch);
}

/// `lumenc` with `args`, run in `dir`, with the per-user data root every
/// platform reads pointed under `data`.
fn lumenc(dir: &Path, data: &Path, args: &[&str]) -> (bool, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_lumenc"))
        .args(args)
        .current_dir(dir)
        .env("XDG_DATA_HOME", data)
        .env("HOME", data)
        .env("APPDATA", data)
        .output()
        .expect("running lumenc");
    // The exit status leads, so a run that fails without a word on stderr
    // (a crash or an abort) still says how it ended.
    let text = format!(
        "{}\n{}{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    (output.status.success(), text)
}

/// An app in `scratch` that depends on the storage and canvas modules and
/// runs `script` as its `main.cdl`.
fn module_app(scratch: &Path, script: &str) -> PathBuf {
    let app = scratch.join("app");
    std::fs::create_dir_all(app.join("src")).expect("create the app");
    std::fs::write(
        app.join("lumen.toml"),
        "[app]\nid = \"dev.lumen.test.std-modules-aot\"\n\n[script]\nengine = \"candela\"\n\n\
         [dependencies]\nlumen-storage = { bundled = true }\n\
         lumen-canvas = { bundled = true }\n\n[mcp]\nport = 0\n",
    )
    .expect("write lumen.toml");
    std::fs::write(
        app.join("src/main.lmn"),
        "<root>\n  <canvas id=\"paint\" width=\"4\" height=\"2\" />\n  <script src=\"main.cdl\" />\n</root>\n",
    )
    .expect("write the markup");
    std::fs::write(app.join("src/main.cdl"), script).expect("write the script");
    app
}

/// Calls into two modules, each answer printed and the storage one read
/// back from the module's file.
const ROUND_TRIP: &str = r#"import "lumen.cdl";

fn stored() -> string {
    storage::set_item("greeting", "kept by the module");
    return string(storage::get_item("greeting"));
}

fn buffer_width() -> int {
    return canvas::buffer_width(canvas::buffer_new(3, 2));
}

fn on_start() {
    print("storage: " + stored());
    print("canvas: " + string(buffer_width()));
}

fn main() {}
"#;

#[test]
fn a_desktop_artifact_calls_the_modules_it_was_compiled_against() {
    let scratch =
        std::env::temp_dir().join(format!("lumen-std-modules-aot-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);
    let app = module_app(&scratch, ROUND_TRIP);
    let data = scratch.join("data");

    let (ok, text) = lumenc(&app, &data, &["check", "."]);
    assert!(ok, "{text}");
    let (ok, text) = lumenc(&app, &data, &["build", ".", "app.lmna"]);
    assert!(ok, "{text}");
    let (ok, text) = lumenc(
        &app,
        &data,
        &[
            "run",
            ".",
            "--artifact",
            "app.lmna",
            "--headless",
            "--ticks",
            "2",
        ],
    );
    assert!(ok, "{text}");
    assert!(text.contains("storage: kept by the module"), "{text}");
    assert!(text.contains("canvas: 3"), "{text}");
    let file = find(&data, lumen_storage::FILE_NAME)
        .unwrap_or_else(|| panic!("no {} under {}", lumen_storage::FILE_NAME, data.display()));
    let kept = std::fs::read_to_string(&file).expect("the module's file reads");
    assert!(kept.contains("kept by the module"), "{kept}");
    let _ = std::fs::remove_dir_all(&scratch);
}

/// The first file called `name` under `dir`.
fn find(dir: &Path, name: &str) -> Option<PathBuf> {
    for entry in std::fs::read_dir(dir).ok()?.filter_map(Result::ok) {
        let path = entry.path();
        if path.is_dir() {
            if let Some(found) = find(&path, name) {
                return Some(found);
            }
        } else if path.file_name().is_some_and(|n| n == name) {
            return Some(path);
        }
    }
    None
}

#[test]
fn a_desktop_image_binds_against_the_real_modules() {
    use lumen_candela::CandelaVmHost;
    use lumen_core::app::App;
    use lumen_script::{ScriptFnRegistry, ScriptHost, ScriptValue};

    let scratch =
        std::env::temp_dir().join(format!("lumen-std-modules-image-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);
    let app_dir = module_app(&scratch, ROUND_TRIP);
    let compiled = lumenc::compile_app(&app_dir).expect("the app compiles for the desktop");
    let image = compiled.scripts[0]
        .bytecode
        .clone()
        .expect("a candela program compiles to an image");

    // The functions the modules themselves register, with nothing the
    // compile declared standing in for them.
    let mut app = App::new();
    app.add_plugin(lumen_storage::StoragePlugin::at(
        scratch.join("storage.json"),
    ));
    app.add_plugin(lumen_canvas::CanvasPlugin::with_caps(1 << 20, 1 << 20, 16));
    let fns = app.world.resource::<ScriptFnRegistry>().fns().to_vec();

    let mut host = CandelaVmHost::new(image);
    for f in &fns {
        host.register_script_fn(f).expect("a module function binds");
    }
    host.load("", "app.lmna")
        .expect("the image loads against the modules");
    let stored = host.call("stored", &[]).expect("stored is callable");
    assert_eq!(
        stored.ret,
        Some(ScriptValue::Str("kept by the module".into()))
    );
    let width = host
        .call("buffer_width", &[])
        .expect("buffer_width is callable");
    assert_eq!(width.ret, Some(ScriptValue::I64(3)));
    let _ = std::fs::remove_dir_all(&scratch);
}

#[test]
fn check_refuses_a_call_the_descriptor_does_not_declare() {
    let scratch = std::env::temp_dir().join(format!(
        "lumen-std-modules-undeclared-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&scratch);
    let app = module_app(
        &scratch,
        "import \"lumen.cdl\";\nfn on_start() { storage::get_everything(); }\nfn main() {}\n",
    );
    let (ok, text) = lumenc(&app, &scratch.join("data"), &["check", "."]);
    assert!(!ok, "{text}");
    assert!(
        text.contains("the `storage` namespace has no `get_everything`"),
        "{text}"
    );
    let _ = std::fs::remove_dir_all(&scratch);
}

#[test]
fn check_passes_the_std_modules_fixture_for_every_target() {
    let (ok, text) = lumenc(&repo(), &std::env::temp_dir(), &["check", APP]);
    assert!(ok, "{text}");
}

/// Calls into every first-party module that has no web half. `main` runs
/// whenever the program is compiled, so its write is the proof that a compile
/// never does a module's work.
const NO_WEB_HALF: &str = r#"import "lumen.cdl";

fn on_start() {
    files::write("started.txt", "written by the module");
    print("fs: " + files::read("started.txt") + " under " + files::data_dir());
    print("download: " + string(download::to_file("http://127.0.0.1:1/none", "none.bin", "dl", "")));
    print("archive: " + string(archive::extract("none.zip", "none", "ar", archive::ExtractOptions::default())));
    print("download cancel: " + string(download::cancel("nothing")));
    print("process: " + string(process::stop("nothing")));
    let opts = process::StartOptions { .. };
    print("process opts: " + string(opts.end_at_exit));
}

fn main() {
    files::write("compiled.txt", "main ran");
}
"#;

#[test]
fn a_desktop_compile_declares_the_modules_with_no_web_half() {
    let scratch =
        std::env::temp_dir().join(format!("lumen-std-modules-no-web-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);
    let app = scratch.join("app");
    std::fs::create_dir_all(app.join("src")).expect("create the app");
    std::fs::write(
        app.join("lumen.toml"),
        "[app]\nid = \"dev.lumen.test.std-modules-no-web\"\n\n[script]\nengine = \"candela\"\n\n\
         [dependencies]\nlumen-archive = { bundled = true }\nlumen-download = { bundled = true }\n\
         lumen-fs = { bundled = true }\nlumen-process = { bundled = true }\n\n[mcp]\nport = 0\n",
    )
    .expect("write lumen.toml");
    std::fs::write(
        app.join("src/main.lmn"),
        "<root>\n  <label text=\"modules\" />\n  <script src=\"main.cdl\" />\n</root>\n",
    )
    .expect("write the markup");
    std::fs::write(app.join("src/main.cdl"), NO_WEB_HALF).expect("write the script");
    let data = scratch.join("data");

    let (ok, text) = lumenc(&app, &data, &["check", "."]);
    assert!(ok, "{text}");
    let (ok, text) = lumenc(&app, &data, &["build", ".", "app.lmna"]);
    assert!(ok, "{text}");
    assert!(
        !app.join("compiled.txt").exists(),
        "a compile ran the module's body"
    );

    let (ok, text) = lumenc(
        &app,
        &data,
        &[
            "run",
            ".",
            "--artifact",
            "app.lmna",
            "--headless",
            "--ticks",
            "2",
        ],
    );
    assert!(ok, "{text}");
    assert!(text.contains("fs: written by the module under "), "{text}");
    assert!(text.contains("process: false"), "{text}");
    assert!(text.contains("process opts: false"), "{text}");
    assert!(text.contains("download: "), "{text}");
    assert!(text.contains("download cancel: false"), "{text}");
    assert!(text.contains("archive: "), "{text}");
    assert!(app.join("compiled.txt").is_file(), "a run runs main");
    let _ = std::fs::remove_dir_all(&scratch);
}

#[test]
fn check_refuses_a_call_a_module_with_no_web_half_does_not_register() {
    let scratch = std::env::temp_dir().join(format!(
        "lumen-std-modules-no-web-undeclared-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&scratch);
    let app = scratch.join("app");
    std::fs::create_dir_all(app.join("src")).expect("create the app");
    std::fs::write(
        app.join("lumen.toml"),
        "[script]\nengine = \"candela\"\n\n[dependencies]\nlumen-fs = { bundled = true }\n",
    )
    .expect("write lumen.toml");
    std::fs::write(
        app.join("src/main.lmn"),
        "<root>\n  <script src=\"main.cdl\" />\n</root>\n",
    )
    .expect("write the markup");
    std::fs::write(
        app.join("src/main.cdl"),
        "import \"lumen.cdl\";\nfn on_start() { files::format_disk(); }\nfn main() {}\n",
    )
    .expect("write the script");
    let (ok, text) = lumenc(&app, &scratch.join("data"), &["check", "."]);
    assert!(!ok, "{text}");
    assert!(
        text.contains("the `files` namespace has no `format_disk`"),
        "{text}"
    );
    let _ = std::fs::remove_dir_all(&scratch);
}
