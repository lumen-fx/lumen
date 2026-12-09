//! The compiled-in shape: [`KeyringPlugin`] installed on a headless app, the
//! way `lumenc run` installs a declared module, driven from candela.
//!
//! Every test here keeps its secrets in keyring-core's in-memory mock store,
//! so none of them reads or writes the keyring of the user running them. The
//! one test that does is opt-in: see
//! [`the_platform_store_keeps_a_secret`].

use std::sync::Arc;

use lumen_candela_dev as _;
use lumen_core::app::App as EcsApp;
use lumen_core::property_store::{PropertyKey, PropertyStore, PropertyValue};
use lumen_ir::artifact::{self, CompiledApp, CompiledScript};
use lumen_ir::layout_ir::{Element, LayoutIR};
use lumen_keyring::KeyringPlugin;
use lumen_keyring::keyring_core::{CredentialStore, Entry, mock};
use lumen_runtime::{RunOptions, build_headless_app};

/// The app directory, the DOM snapshot, and the property store are
/// process-global, so the headless apps here run one at a time.
static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn scratch(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "lumen-keyring-plugin-{}-{name}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp app dir");
    std::fs::write(
        dir.join("lumen.toml"),
        "[app]\nid = \"dev.lumen.keyring-test\"\n\n[mcp]\nport = 0\n",
    )
    .expect("lumen.toml");
    dir
}

/// Build a headless app in `dir` running `source` with `plugin`, and run one
/// tick.
fn run(dir: &std::path::Path, plugin: KeyringPlugin, source: &str) -> EcsApp {
    let bytes = artifact::serialize(&CompiledApp {
        ir: LayoutIR {
            root: Element {
                tag: "root".to_string(),
                ..Default::default()
            },
            ..Default::default()
        },
        scripts: vec![CompiledScript {
            engine: "candela".to_string(),
            module: "lumen-candela-dev".to_string(),
            source: source.to_string(),
            bytecode: None,
            source_map: Default::default(),
        }],
        ..Default::default()
    })
    .expect("serialize artifact");
    let mut opts = RunOptions::new(dir)
        .with_artifact_bytes(bytes)
        .with_plugin(plugin);
    opts.bounded = true;
    let (mut app, _window) = build_headless_app(opts).expect("build headless app");
    app.tick();
    app
}

fn signal(app: &EcsApp, name: &str) -> Option<String> {
    match app
        .world
        .resource::<PropertyStore>()
        .get(&PropertyKey::global(name))
    {
        Some(PropertyValue::Str(s)) => Some(s.to_string()),
        other => other.map(|v| format!("{v:?}")),
    }
}

const ROUND_TRIP: &str = r#"import "lumen.cdl";

fn on_start() {
    lumen::signal_set("before", string(keyring::get("alice")));
    keyring::set("alice", "hunter2");
    lumen::signal_set("after", string(keyring::get("alice")));
    lumen::signal_set_bool("deleted", keyring::delete("alice"));
    lumen::signal_set_bool("again", keyring::delete("alice"));
    lumen::signal_set("gone", string(keyring::get("alice")));
    keyring::set("bob", "kept");
}

fn main() {}
"#;

#[test]
fn a_script_keeps_reads_and_forgets_a_secret_under_the_app_id() {
    let _guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let dir = scratch("round-trip");
    let store: Arc<CredentialStore> = mock::Store::new().expect("the mock store opens");
    let app = run(
        &dir,
        KeyringPlugin::default().with_store(Arc::clone(&store)),
        ROUND_TRIP,
    );
    assert_eq!(signal(&app, "before").as_deref(), Some("null"));
    assert_eq!(signal(&app, "after").as_deref(), Some("hunter2"));
    assert_eq!(signal(&app, "deleted").as_deref(), Some("true"));
    assert_eq!(signal(&app, "again").as_deref(), Some("false"));
    assert_eq!(signal(&app, "gone").as_deref(), Some("null"));
    drop(app);
    // The secret the script left went under the app's id.
    let kept = Entry::new_in_store(&store, "dev.lumen.keyring-test", "bob")
        .and_then(|e| e.get_password())
        .expect("the secret is in the store under the app id");
    assert_eq!(kept, "kept");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_configured_service_replaces_the_app_id() {
    let _guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let dir = scratch("service");
    let store: Arc<CredentialStore> = mock::Store::new().expect("the mock store opens");
    drop(run(
        &dir,
        KeyringPlugin::default()
            .service("com.example.mail")
            .with_store(Arc::clone(&store)),
        ROUND_TRIP,
    ));
    let kept = Entry::new_in_store(&store, "com.example.mail", "bob")
        .and_then(|e| e.get_password())
        .expect("the secret is under the configured service");
    assert_eq!(kept, "kept");
    assert!(
        Entry::new_in_store(&store, "dev.lumen.keyring-test", "bob")
            .and_then(|e| e.get_password())
            .is_err()
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The platform's own store, end to end: the Secret Service on Linux, the
/// Keychain on macOS, the Credential Manager on Windows. It writes, reads
/// and deletes one secret under the service `dev.lumen.keyring-live-test`,
/// so it is opt-in. Run it by hand, in a desktop session with an unlocked
/// keyring:
///
/// ```sh
/// cargo test -p lumen-keyring --test plugin -- --ignored
/// ```
#[test]
#[ignore = "writes to the keyring of the user running it; run by hand with --ignored"]
fn the_platform_store_keeps_a_secret() {
    let _guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let dir = scratch("live");
    let app = run(
        &dir,
        KeyringPlugin::default().service("dev.lumen.keyring-live-test"),
        r#"import "lumen.cdl";

fn on_start() {
    keyring::set("live-test", "s3cret");
    lumen::signal_set("read", string(keyring::get("live-test")));
    lumen::signal_set_bool("deleted", keyring::delete("live-test"));
    lumen::signal_set("gone", string(keyring::get("live-test")));
}

fn main() {}
"#,
    );
    assert_eq!(signal(&app, "read").as_deref(), Some("s3cret"));
    assert_eq!(signal(&app, "deleted").as_deref(), Some("true"));
    assert_eq!(signal(&app, "gone").as_deref(), Some("null"));
    let _ = std::fs::remove_dir_all(&dir);
}
