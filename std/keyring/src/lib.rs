//! Secrets an app keeps in the OS credential store.
//!
//! Install [`KeyringPlugin`] and the app gains the `keyring` namespace, in
//! every host:
//!
//! ```text
//! keyring::set(account, secret)       keep `secret` for `account`
//! keyring::get(account) -> string?    the secret, or null when there is none
//! keyring::delete(account) -> bool    forget it; false when there was none
//! ```
//!
//! A secret is named by a service and an account. The account is the
//! script's to give; the service is the app's id unless the module's
//! `service` config key names another, so two apps on one machine keep their
//! secrets apart without either spelling it out.
//!
//! The store is the platform's own: the Keychain on macOS, the Credential
//! Manager on Windows, and the Secret Service (GNOME Keyring, KWallet) over
//! D-Bus on Linux and the BSDs. It is opened at the first call, not when the
//! app starts. A store that refuses, is locked, or is not running raises in
//! the script with the reason the OS gave.
//!
//! A browser has no credential store a page can trust with a secret, so the
//! web half raises `keyring::<function> runs only on the desktop` rather than
//! keeping secrets in page storage.
//!
//! ```toml
//! [dependencies]
//! lumen-keyring = { bundled = true }
//! ```

#![forbid(unsafe_code)]
#![warn(missing_docs)]

use std::sync::{Arc, Mutex};

use keyring_core::{CredentialStore, Entry, Error};
use lumen_module::ModuleConfig;
use lumen_module::lumen_core::app::{App, Plugin};
use lumen_module::lumen_core::app_paths;
use lumen_module::lumen_script::{ScriptFn, ScriptFnAppExt, ScriptFnBody, ScriptValue};

pub use keyring_core;

/// The web half's descriptor, which is where this module's functions are
/// declared.
pub const DESCRIPTOR: &str = include_str!("../web/lumen-addon.toml");

/// The module's name, as an app declares it.
pub const NAME: &str = "lumen-keyring";

/// Opens the credential store the first call uses.
type OpenStore = Arc<dyn Fn() -> Result<Arc<CredentialStore>, Error> + Send + Sync>;

/// The OS credential store for a Lumen app: install it and the `keyring`
/// functions exist.
///
/// Ships as the bundled `lumen-keyring` runtime module, and works the same
/// added as an ordinary plugin in a static build.
#[derive(Clone)]
pub struct KeyringPlugin {
    service: Option<String>,
    open: OpenStore,
}

impl Default for KeyringPlugin {
    fn default() -> Self {
        Self {
            service: None,
            open: Arc::new(platform_store),
        }
    }
}

impl std::fmt::Debug for KeyringPlugin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KeyringPlugin")
            .field("service", &self.service)
            .finish_non_exhaustive()
    }
}

impl KeyringPlugin {
    /// Build from the module's `config` table: `service` names the service
    /// the secrets are kept under, in place of the app's id.
    #[must_use]
    pub fn new(config: &ModuleConfig) -> Self {
        match config.str("service").filter(|s| !s.is_empty()) {
            Some(service) => Self::default().service(service),
            None => Self::default(),
        }
    }

    /// Keep the secrets under `service` rather than the app's id.
    #[must_use]
    pub fn service(mut self, service: impl Into<String>) -> Self {
        self.service = Some(service.into());
        self
    }

    /// Keep the secrets in `store` rather than the platform's own, such as
    /// `keyring_core::mock::Store::new()` in a test that must not touch the
    /// user's keyring.
    #[must_use]
    pub fn with_store(mut self, store: Arc<CredentialStore>) -> Self {
        self.open = Arc::new(move || Ok(Arc::clone(&store)));
        self
    }
}

impl Plugin for KeyringPlugin {
    fn build(self, app: &mut App) {
        match script_fns(&Keyring::new(self)) {
            Ok(fns) => {
                app.add_script_fns(fns);
            }
            Err(reason) => eprintln!("lumen-runtime: {reason}"),
        }
    }
}

/// The platform's credential store.
#[cfg(target_os = "macos")]
fn platform_store() -> Result<Arc<CredentialStore>, Error> {
    Ok(apple_native_keyring_store::keychain::Store::new()?)
}

/// The platform's credential store.
#[cfg(windows)]
fn platform_store() -> Result<Arc<CredentialStore>, Error> {
    Ok(windows_native_keyring_store::Store::new()?)
}

/// The platform's credential store.
#[cfg(all(unix, not(target_os = "macos")))]
fn platform_store() -> Result<Arc<CredentialStore>, Error> {
    Ok(zbus_secret_service_keyring_store::Store::new()?)
}

/// The store, opened at the first call, and the service the secrets go
/// under.
#[derive(Clone)]
struct Keyring {
    service: Option<String>,
    open: OpenStore,
    store: Arc<Mutex<Option<Arc<CredentialStore>>>>,
}

impl Keyring {
    fn new(plugin: KeyringPlugin) -> Self {
        Self {
            service: plugin.service,
            open: plugin.open,
            store: Arc::default(),
        }
    }

    /// The service a secret is kept under: the configured one, else the
    /// app's id, read at the call because the app publishes its id after the
    /// plugin builds.
    fn service(&self) -> String {
        self.service.clone().unwrap_or_else(app_paths::app_id)
    }

    /// The entry for `account`, opening the store if this is the first call.
    /// A store that did not open is tried again at the next call: the
    /// keyring daemon may have started since.
    fn entry(&self, function: &str, account: &str) -> Result<Entry, String> {
        if account.is_empty() {
            return Err(format!("keyring::{function}: the account is empty"));
        }
        let store = {
            let mut slot = self.store.lock().unwrap_or_else(|e| e.into_inner());
            match slot.as_ref() {
                Some(store) => Arc::clone(store),
                None => {
                    let store = (self.open)().map_err(|e| {
                        format!("keyring::{function}: the credential store did not open: {e}")
                    })?;
                    *slot = Some(Arc::clone(&store));
                    store
                }
            }
        };
        Entry::new_in_store(&store, &self.service(), account).map_err(|e| failed(function, &e))
    }

    fn set(&self, account: &str, secret: &str) -> Result<(), String> {
        self.entry("set", account)?
            .set_password(secret)
            .map_err(|e| failed("set", &e))
    }

    fn get(&self, account: &str) -> Result<Option<String>, String> {
        match self.entry("get", account)?.get_password() {
            Ok(secret) => Ok(Some(secret)),
            Err(Error::NoEntry) => Ok(None),
            Err(e) => Err(failed("get", &e)),
        }
    }

    fn delete(&self, account: &str) -> Result<bool, String> {
        match self.entry("delete", account)?.delete_credential() {
            Ok(()) => Ok(true),
            Err(Error::NoEntry) => Ok(false),
            Err(e) => Err(failed("delete", &e)),
        }
    }
}

/// What a script sees when the store refused: the function and the OS's
/// reason.
fn failed(function: &str, error: &Error) -> String {
    format!("keyring::{function}: {error}")
}

/// The three functions, bound to `keyring`.
fn script_fns(keyring: &Keyring) -> Result<Vec<ScriptFn>, String> {
    let set: ScriptFnBody = {
        let keyring = keyring.clone();
        Arc::new(move |cx| {
            // A null secret is no secret: storing it would read back as an
            // empty string, which a script cannot tell from one it kept.
            if matches!(cx.arg_ref(1), ScriptValue::Unit) {
                return Err(
                    "keyring::set: the secret is null; keyring::delete forgets an account"
                        .to_string(),
                );
            }
            keyring.set(&cx.str_arg(0), &cx.str_arg(1))?;
            Ok(ScriptValue::Unit)
        })
    };
    let get: ScriptFnBody = {
        let keyring = keyring.clone();
        Arc::new(move |cx| {
            Ok(keyring
                .get(&cx.str_arg(0))?
                .map_or(ScriptValue::Unit, ScriptValue::Str))
        })
    };
    let delete: ScriptFnBody = {
        let keyring = keyring.clone();
        Arc::new(move |cx| Ok(ScriptValue::Bool(keyring.delete(&cx.str_arg(0))?)))
    };
    lumen_module::web_half_fns(
        NAME,
        DESCRIPTOR,
        vec![
            ("set".into(), set),
            ("get".into(), get),
            ("delete".into(), delete),
        ],
    )
}

lumen_module::lumen_module!("lumen-keyring", |config: lumen_module::ModuleConfig| {
    KeyringPlugin::new(&config)
});

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use keyring_core::mock;
    use lumen_module::lumen_script::ScriptFnCx;

    use super::*;

    fn mock_keyring() -> Keyring {
        Keyring::new(
            KeyringPlugin::default()
                .service("lumen-keyring-tests")
                .with_store(mock::Store::new().expect("the mock store opens")),
        )
    }

    fn call(fns: &[ScriptFn], name: &str, args: &[ScriptValue]) -> Result<ScriptValue, String> {
        let f = fns
            .iter()
            .find(|f| f.name == name)
            .expect("the function exists");
        let mut out = Vec::new();
        (f.body)(&mut ScriptFnCx::new(args, &mut out))
    }

    fn s(text: &str) -> ScriptValue {
        ScriptValue::Str(text.to_string())
    }

    /// One surface on every target: every function the web half declares
    /// has a desktop body.
    #[test]
    fn the_desktop_half_answers_every_function_the_web_half_declares() {
        let fns = script_fns(&mock_keyring()).expect("every function has a body");
        let declared =
            lumen_module::describe_web_half(NAME, DESCRIPTOR).expect("the descriptor reads");
        let names: Vec<&str> = fns.iter().map(|f| f.name.as_str()).collect();
        let expected: Vec<&str> = declared.functions.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, expected);
    }

    #[test]
    fn a_secret_set_is_read_back_and_deleted_once() {
        let fns = script_fns(&mock_keyring()).expect("the functions bind");
        assert_eq!(call(&fns, "get", &[s("alice")]), Ok(ScriptValue::Unit));
        assert_eq!(
            call(&fns, "set", &[s("alice"), s("hunter2")]),
            Ok(ScriptValue::Unit)
        );
        assert_eq!(call(&fns, "get", &[s("alice")]), Ok(s("hunter2")));
        call(&fns, "set", &[s("alice"), s("changed")]).expect("an overwrite works");
        assert_eq!(call(&fns, "get", &[s("alice")]), Ok(s("changed")));
        assert_eq!(call(&fns, "get", &[s("bob")]), Ok(ScriptValue::Unit));
        assert_eq!(
            call(&fns, "delete", &[s("alice")]),
            Ok(ScriptValue::Bool(true))
        );
        assert_eq!(
            call(&fns, "delete", &[s("alice")]),
            Ok(ScriptValue::Bool(false))
        );
        assert_eq!(call(&fns, "get", &[s("alice")]), Ok(ScriptValue::Unit));
    }

    #[test]
    fn two_services_keep_their_secrets_apart() {
        let store: Arc<CredentialStore> = mock::Store::new().expect("the mock store opens");
        let one = Keyring::new(
            KeyringPlugin::default()
                .service("one")
                .with_store(Arc::clone(&store)),
        );
        let two = Keyring::new(KeyringPlugin::default().service("two").with_store(store));
        one.set("alice", "first").expect("set");
        assert_eq!(two.get("alice"), Ok(None));
        two.set("alice", "second").expect("set");
        assert_eq!(one.get("alice"), Ok(Some("first".to_string())));
    }

    #[test]
    fn the_service_is_the_app_id_unless_configured() {
        let unset = Keyring::new(KeyringPlugin::new(&ModuleConfig::default()));
        assert_eq!(unset.service(), app_paths::app_id());
        let configured = Keyring::new(KeyringPlugin::default().service("com.example.mail"));
        assert_eq!(configured.service(), "com.example.mail");
    }

    #[test]
    fn an_empty_account_raises() {
        let fns = script_fns(&mock_keyring()).expect("the functions bind");
        assert_eq!(
            call(&fns, "get", &[s("")]),
            Err("keyring::get: the account is empty".to_string())
        );
    }

    #[test]
    fn a_null_secret_raises_and_keeps_what_was_there() {
        let fns = script_fns(&mock_keyring()).expect("the functions bind");
        call(&fns, "set", &[s("alice"), s("kept")]).expect("set");
        let raised = "keyring::set: the secret is null; keyring::delete forgets an account";
        assert_eq!(
            call(&fns, "set", &[s("alice"), ScriptValue::Unit]),
            Err(raised.to_string())
        );
        assert_eq!(call(&fns, "set", &[s("alice")]), Err(raised.to_string()));
        assert_eq!(call(&fns, "get", &[s("alice")]), Ok(s("kept")));
        // An empty string is a secret like any other.
        call(&fns, "set", &[s("alice"), s("")]).expect("set");
        assert_eq!(call(&fns, "get", &[s("alice")]), Ok(s("")));
    }

    #[test]
    fn a_store_that_refuses_raises_with_its_reason() {
        let keyring = mock_keyring();
        keyring.set("alice", "pw").expect("set");
        let entry = keyring.entry("get", "alice").expect("the entry");
        let cred: &mock::Cred = entry.as_any().downcast_ref().expect("a mock credential");
        cred.set_error(Error::NoStorageAccess(Box::new(std::io::Error::other(
            "the keyring is locked",
        ))));
        let raised = keyring.get("alice").expect_err("the refusal raises");
        assert_eq!(
            raised,
            "keyring::get: Couldn't access platform storage: the keyring is locked"
        );
        // The error was one call's: the next call reads the secret again.
        assert_eq!(keyring.get("alice"), Ok(Some("pw".to_string())));
    }

    #[test]
    fn a_store_that_does_not_open_raises_and_is_tried_again() {
        let tries = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&tries);
        let keyring = Keyring::new(KeyringPlugin {
            service: Some("s".to_string()),
            open: Arc::new(move || {
                counted.fetch_add(1, Ordering::Relaxed);
                Err(Error::NoStorageAccess(Box::new(std::io::Error::other(
                    "org.freedesktop.secrets was not provided by any .service files",
                ))))
            }),
        });
        let raised = keyring.set("alice", "pw").expect_err("no store");
        assert!(
            raised.starts_with("keyring::set: the credential store did not open: "),
            "{raised}"
        );
        assert!(raised.contains("org.freedesktop.secrets"), "{raised}");
        let _ = keyring.get("alice");
        assert_eq!(tries.load(Ordering::Relaxed), 2);
    }
}
