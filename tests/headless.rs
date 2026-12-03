//! Integration coverage for the ABI 0.3 additions that need the full
//! `lumenc` runtime: eager `lumen_app_new` directory validation and the
//! `lumen_app_run_headless` tick driver. These can't live in the unit
//! test module because they build a real app (plugin stack, script host)
//! from an on-disk fixture.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::path::PathBuf;

use lumen::{
    LumenArrayView, LumenCloseFn, LumenFn, LumenKind, LumenMapEntry, LumenMapView, LumenReadyFn,
    LumenStatus, LumenTimerFn, LumenValue, LumenValueData, LumenWatchFn, lumen_app_expose,
    lumen_app_free, lumen_app_new, lumen_app_on_close, lumen_app_on_ready, lumen_app_run_headless,
    lumen_get_by_id, lumen_last_error, lumen_signal_get_str, lumen_signal_set_int64,
    lumen_signal_set_str, lumen_signal_unwatch, lumen_signal_watch, lumen_window_clear_timer,
    lumen_window_set_interval, lumen_window_set_timeout,
};
use std::sync::Mutex;
use std::sync::atomic::{AtomicI64, Ordering};

// The Rhai and Lua hosts the cross-language cases run, registered through
// their module constructors.
use lumen_lua as _;
use lumen_rhai as _;

/// Every test here that builds a whole app and ticks it takes this lock,
/// including the ones that reach an app through a helper. An app is not a
/// process-local object: it publishes the DOM index, the node-handle
/// registry, the event-binding registry, the global property store and
/// the last-error slot, and its plugin stack constructs OS host
/// resources (hotkey manager, notifier, tray, clipboard) that several
/// platforms bind to one per process. libtest runs the tests in this
/// binary on parallel threads, so without this lock two or three apps
/// exist at once and take turns overwriting each other's globals; on
/// macOS the OS-side constructors trap rather than misbehave, which
/// kills the whole binary with no test output. One app at a time.
///
/// Same treatment the candela hot-reload suite and the FFI dom-query
/// pair already get.
static APP_ISOLATION: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn isolate() -> std::sync::MutexGuard<'static, ()> {
    APP_ISOLATION
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Write a minimal, self-contained app fixture into a fresh temp dir.
/// MCP is disabled (`[mcp] port = 0`) so the headless run doesn't bind a
/// socket in CI.
fn write_fixture(name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!("lumen_headless_{name}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(
        dir.join("lumen.toml"),
        "[app]\nentry = \"main.lmn\"\n\n[mcp]\nport = 0\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("src").join("main.lmn"),
        "<root>\n  <label id=\"lbl\" bind-text=\"msg\" text=\"hi\" />\n</root>\n",
    )
    .unwrap();
    dir
}

fn last_error() -> String {
    let p = unsafe { lumen_last_error() };
    if p.is_null() {
        String::new()
    } else {
        unsafe { std::ffi::CStr::from_ptr(p) }
            .to_string_lossy()
            .into_owned()
    }
}

#[test]
fn app_new_rejects_missing_directory() {
    let _isolated = isolate();
    let bogus = CString::new("/definitely/not/a/lumen/app/dir/xyzzy").unwrap();
    let handle = unsafe { lumen_app_new(bogus.as_ptr()) };
    assert!(
        handle.is_null(),
        "lumen_app_new must reject a nonexistent directory eagerly (ABI 0.3)"
    );
    assert!(
        !last_error().is_empty(),
        "a rejected lumen_app_new should set a last-error message"
    );
}

#[test]
fn app_new_rejects_dir_without_manifest() {
    let _isolated = isolate();
    let mut dir = std::env::temp_dir();
    dir.push(format!("lumen_empty_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let cdir = CString::new(dir.to_str().unwrap()).unwrap();
    let handle = unsafe { lumen_app_new(cdir.as_ptr()) };
    assert!(
        handle.is_null(),
        "a directory with neither src/main.lmn nor lumen.toml must be rejected"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn app_new_accepts_valid_dir_and_runs_headless() {
    let _isolated = isolate();
    let dir = write_fixture("basic");
    let cdir = CString::new(dir.to_str().unwrap()).unwrap();
    let handle = unsafe { lumen_app_new(cdir.as_ptr()) };
    assert!(
        !handle.is_null(),
        "valid app dir must construct: {}",
        last_error()
    );

    // Drive a handful of ticks headlessly. Should build the full app,
    // run the schedule, and return OK without opening a window.
    let status = unsafe { lumen_app_run_headless(handle, 3) };
    assert_eq!(
        status,
        LumenStatus::Ok,
        "headless run should succeed: {}",
        last_error()
    );
    // handle is consumed by lumen_app_run_headless; do not free it.
    let _ = std::fs::remove_dir_all(&dir);
}

/// What the ready hook saw: `lbl`'s handle, and how many times it ran.
static READY_NODE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static READY_RUNS: AtomicI64 = AtomicI64::new(0);

extern "C" fn on_ready(_ud: *mut c_void) {
    READY_RUNS.fetch_add(1, Ordering::SeqCst);
    let id = CString::new("lbl").unwrap();
    let mut node = 0u64;
    assert_eq!(
        unsafe { lumen_get_by_id(id.as_ptr(), &mut node) },
        LumenStatus::Ok
    );
    READY_NODE.store(node, Ordering::SeqCst);
}

#[test]
fn ready_hook_fires_once_with_the_tree_queryable() {
    let _isolated = isolate();
    let dir = write_fixture("ready");
    let cdir = CString::new(dir.to_str().unwrap()).unwrap();
    let handle = unsafe { lumen_app_new(cdir.as_ptr()) };
    assert!(!handle.is_null(), "{}", last_error());
    READY_RUNS.store(0, Ordering::SeqCst);
    READY_NODE.store(0, Ordering::SeqCst);
    let cb: LumenReadyFn = on_ready;
    assert_eq!(
        unsafe { lumen_app_on_ready(handle, None, std::ptr::null_mut()) },
        LumenStatus::ErrBadArg
    );
    assert_eq!(
        unsafe { lumen_app_on_ready(std::ptr::null_mut(), Some(cb), std::ptr::null_mut()) },
        LumenStatus::ErrInvalidHandle
    );
    assert_eq!(
        unsafe { lumen_app_on_ready(handle, Some(cb), std::ptr::null_mut()) },
        LumenStatus::Ok
    );
    assert_eq!(
        unsafe { lumen_app_run_headless(handle, 4) },
        LumenStatus::Ok,
        "{}",
        last_error()
    );
    assert_eq!(READY_RUNS.load(Ordering::SeqCst), 1, "the hook runs once");
    assert_ne!(
        READY_NODE.load(Ordering::SeqCst),
        0,
        "get_by_id resolves inside the hook"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

static TICKS: AtomicI64 = AtomicI64::new(0);
static TIMEOUTS: AtomicI64 = AtomicI64::new(0);
static RELEASES: AtomicI64 = AtomicI64::new(0);
static INTERVAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

extern "C" fn on_interval(_ud: *mut c_void) {
    // Clears itself on the third call, from inside its own callback.
    if TICKS.fetch_add(1, Ordering::SeqCst) == 2 {
        lumen_window_clear_timer(INTERVAL.load(Ordering::SeqCst));
    }
}

extern "C" fn on_timeout(_ud: *mut c_void) {
    TIMEOUTS.fetch_add(1, Ordering::SeqCst);
}

extern "C" fn count_release(_ud: *mut c_void) {
    RELEASES.fetch_add(1, Ordering::SeqCst);
}

#[test]
fn timers_fire_on_the_tick_thread_and_release_once_done() {
    let _isolated = isolate();
    let dir = write_fixture("timers");
    let cdir = CString::new(dir.to_str().unwrap()).unwrap();
    let handle = unsafe { lumen_app_new(cdir.as_ptr()) };
    assert!(!handle.is_null(), "{}", last_error());
    TICKS.store(0, Ordering::SeqCst);
    TIMEOUTS.store(0, Ordering::SeqCst);
    RELEASES.store(0, Ordering::SeqCst);
    let every: LumenTimerFn = on_interval;
    let once: LumenTimerFn = on_timeout;
    let interval = unsafe {
        lumen_window_set_interval(0.0, Some(every), std::ptr::null_mut(), Some(count_release))
    };
    assert_ne!(interval, 0);
    INTERVAL.store(interval, Ordering::SeqCst);
    let timeout = unsafe {
        lumen_window_set_timeout(0.0, Some(once), std::ptr::null_mut(), Some(count_release))
    };
    assert_ne!(timeout, 0);
    // A timer that never fires, cleared before the run: released at once.
    let never = unsafe {
        lumen_window_set_timeout(
            3600.0,
            Some(once),
            std::ptr::null_mut(),
            Some(count_release),
        )
    };
    assert_eq!(lumen_window_clear_timer(never), LumenStatus::Ok);
    assert_eq!(RELEASES.load(Ordering::SeqCst), 1);
    // A bad delay is refused, and its user data released.
    let refused = unsafe {
        lumen_window_set_timeout(-1.0, Some(once), std::ptr::null_mut(), Some(count_release))
    };
    assert_eq!(refused, 0);
    assert_eq!(RELEASES.load(Ordering::SeqCst), 2);

    assert_eq!(
        unsafe { lumen_app_run_headless(handle, 8) },
        LumenStatus::Ok,
        "{}",
        last_error()
    );
    assert_eq!(
        TICKS.load(Ordering::SeqCst),
        3,
        "the interval cleared itself"
    );
    assert_eq!(TIMEOUTS.load(Ordering::SeqCst), 1, "a timeout fires once");
    assert_eq!(
        RELEASES.load(Ordering::SeqCst),
        4,
        "the fired timeout and the cleared interval are released"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

extern "C" fn allow_close(_ud: *mut c_void) -> c_int {
    1
}

#[test]
fn on_close_registration_replaces_and_rejects_nulls() {
    let _isolated = isolate();
    let dir = write_fixture("onclose");
    let cdir = CString::new(dir.to_str().unwrap()).unwrap();
    let handle = unsafe { lumen_app_new(cdir.as_ptr()) };
    assert!(!handle.is_null());

    let cb: LumenCloseFn = allow_close;
    // First registration.
    assert_eq!(
        unsafe { lumen_app_on_close(handle, Some(cb), std::ptr::null_mut()) },
        LumenStatus::Ok
    );
    // Second registration is accepted (replaces the first).
    assert_eq!(
        unsafe { lumen_app_on_close(handle, Some(cb), std::ptr::null_mut()) },
        LumenStatus::Ok
    );
    // Null callback rejected.
    assert_eq!(
        unsafe { lumen_app_on_close(handle, None, std::ptr::null_mut()) },
        LumenStatus::ErrBadArg
    );
    // Null handle rejected.
    assert_eq!(
        unsafe { lumen_app_on_close(std::ptr::null_mut(), Some(cb), std::ptr::null_mut()) },
        LumenStatus::ErrInvalidHandle
    );
    // Building headless with a registered close hook must not panic. The
    // router system installs; with no OS close request and no
    // `lumen_window_close` / `lumen_app_quit`, the hook never fires.
    assert_eq!(
        unsafe { lumen_app_run_headless(handle, 2) },
        LumenStatus::Ok
    );
    let _ = std::fs::remove_dir_all(&dir);
}

// Records the last int value delivered to a watch callback, so the test
// can assert the subscription fired during the headless run.
static WATCH_SEEN: AtomicI64 = AtomicI64::new(i64::MIN);

extern "C" fn record_int_watch(_name: *const c_char, value: *const LumenValue, _ud: *mut c_void) {
    if value.is_null() {
        return;
    }
    // The fixture watches an int64 signal, delivered as a LUMEN_INT payload.
    let v = unsafe { &*value };
    WATCH_SEEN.store(unsafe { v.as_.integer }, Ordering::SeqCst);
}

#[test]
fn signal_watch_fires_during_headless_run() {
    let _isolated = isolate();
    let dir = write_fixture("watch");
    let cdir = CString::new(dir.to_str().unwrap()).unwrap();
    let handle = unsafe { lumen_app_new(cdir.as_ptr()) };
    assert!(
        !handle.is_null(),
        "valid app dir must construct: {}",
        last_error()
    );

    // Seed a typed signal before the run, register a watcher for it, then
    // tick headlessly. The watcher must fire on the tick the value lands
    // in the PropertyStore (real commit-fired subscription, no polling).
    let name = CString::new("watched_count").unwrap();
    WATCH_SEEN.store(-1, Ordering::SeqCst);
    assert_eq!(
        unsafe { lumen_signal_set_int64(name.as_ptr(), 42) },
        LumenStatus::Ok
    );
    let cb: LumenWatchFn = record_int_watch;
    let token = unsafe { lumen_signal_watch(name.as_ptr(), Some(cb), std::ptr::null_mut(), None) };
    assert_ne!(token, 0);

    let status = unsafe { lumen_app_run_headless(handle, 4) };
    assert_eq!(
        status,
        LumenStatus::Ok,
        "headless run should succeed: {}",
        last_error()
    );
    assert_eq!(
        WATCH_SEEN.load(Ordering::SeqCst),
        42,
        "the watcher must fire with the seeded value once it commits to the PropertyStore"
    );
    assert_eq!(lumen_signal_unwatch(token), LumenStatus::Ok);
    let _ = std::fs::remove_dir_all(&dir);
}

// Records the last string value delivered to a watch callback.
static STR_WATCH_SEEN: Mutex<Option<String>> = Mutex::new(None);

extern "C" fn record_str_watch(_name: *const c_char, value: *const LumenValue, _ud: *mut c_void) {
    if value.is_null() {
        return;
    }
    let v = unsafe { &*value };
    if v.kind != LumenKind::String {
        return;
    }
    let p = unsafe { v.as_.string };
    if p.is_null() {
        return;
    }
    let s = unsafe { std::ffi::CStr::from_ptr(p) }
        .to_string_lossy()
        .into_owned();
    *STR_WATCH_SEEN.lock().unwrap() = Some(s);
}

#[test]
fn string_signal_reaches_the_store_during_a_headless_run() {
    let _isolated = isolate();
    let dir = write_fixture("str");
    let cdir = CString::new(dir.to_str().unwrap()).unwrap();
    let handle = unsafe { lumen_app_new(cdir.as_ptr()) };
    assert!(
        !handle.is_null(),
        "valid app dir must construct: {}",
        last_error()
    );

    // A signal the fixture markup does not bind, so the only writer is
    // this test. (`msg`, which the fixture's <label bind-text="msg">
    // reads, is seeded from the element's own text on the first tick.)
    let name = CString::new("embedder_note").unwrap();
    let value = CString::new("from the embedder").unwrap();
    *STR_WATCH_SEEN.lock().unwrap() = None;
    assert_eq!(
        unsafe { lumen_signal_set_str(name.as_ptr(), value.as_ptr()) },
        LumenStatus::Ok
    );

    // Read back before the run: the setter records the value at once.
    let mut buf = [0i8; 64];
    let mut out_len: usize = 0;
    assert_eq!(
        unsafe { lumen_signal_get_str(name.as_ptr(), buf.as_mut_ptr(), buf.len(), &mut out_len) },
        LumenStatus::Ok
    );
    assert_eq!(
        unsafe { std::ffi::CStr::from_ptr(buf.as_ptr()) }
            .to_str()
            .unwrap(),
        "from the embedder"
    );

    let cb: LumenWatchFn = record_str_watch;
    let token = unsafe { lumen_signal_watch(name.as_ptr(), Some(cb), std::ptr::null_mut(), None) };
    assert_ne!(token, 0);
    assert_eq!(
        unsafe { lumen_app_run_headless(handle, 4) },
        LumenStatus::Ok,
        "headless run should succeed: {}",
        last_error()
    );
    assert_eq!(
        STR_WATCH_SEEN.lock().unwrap().as_deref(),
        Some("from the embedder"),
        "the string setter must commit a string cell the watcher observes"
    );
    assert_eq!(lumen_signal_unwatch(token), LumenStatus::Ok);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn get_str_rejects_an_unset_signal() {
    let name = CString::new("never_set_str_signal").unwrap();
    let mut buf = [0i8; 8];
    let mut out_len: usize = 0;
    assert_eq!(
        unsafe { lumen_signal_get_str(name.as_ptr(), buf.as_mut_ptr(), buf.len(), &mut out_len) },
        LumenStatus::ErrBadArg
    );
}

#[test]
fn signal_watch_rejects_null_args() {
    let _isolated = isolate();
    let name = CString::new("watch_null_test").unwrap();
    let cb: LumenWatchFn = record_int_watch;
    // Null callback rejected.
    assert_eq!(
        unsafe { lumen_signal_watch(name.as_ptr(), None, std::ptr::null_mut(), None) },
        0
    );
    // Null name rejected.
    assert_eq!(
        unsafe { lumen_signal_watch(std::ptr::null(), Some(cb), std::ptr::null_mut(), None) },
        0
    );
}

// -- Exposed-callback parity across the three script hosts -----------------
//
// `lumen_app_expose` registers into every host, so the same C callback is
// callable from Rhai, Lua, and candela. Each test writes a one-file app in one
// language whose `on_start` calls the exposed function twice, feeding the first
// call's return value back into the second. The callback records the second
// call's first argument, which proves both directions of the marshaling:
// arguments reach C, and the returned `LumenValue` reaches the script.

/// Argument the exposed callback last received, one slot per host so the three
/// tests stay independent under the default parallel test runner.
static RHAI_ECHO: AtomicI64 = AtomicI64::new(i64::MIN);
static LUA_ECHO: AtomicI64 = AtomicI64::new(i64::MIN);
static CANDELA_ECHO: AtomicI64 = AtomicI64::new(i64::MIN);

/// Borrow the argument vector a [`LumenFn`] was handed.
fn args_of<'a>(argc: c_int, argv: *const LumenValue) -> &'a [LumenValue] {
    if argv.is_null() || argc <= 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(argv, argc as usize) }
    }
}

/// Sum two int arguments through the out-parameter, recording the first
/// one into `slot`.
fn sum_into(slot: &AtomicI64, out: *mut LumenValue, argc: c_int, argv: *const LumenValue) {
    let args = args_of(argc, argv);
    let int_at = |i: usize| -> i64 { args.get(i).map(|v| unsafe { v.as_.integer }).unwrap_or(0) };
    slot.store(int_at(0), Ordering::SeqCst);
    unsafe {
        *out = LumenValue {
            kind: LumenKind::Int,
            as_: LumenValueData {
                integer: int_at(0) + int_at(1),
            },
        };
    }
}

unsafe extern "C" fn rhai_sum(
    out: *mut LumenValue,
    argc: c_int,
    argv: *const LumenValue,
    _ud: *mut c_void,
) {
    sum_into(&RHAI_ECHO, out, argc, argv);
}

unsafe extern "C" fn lua_sum(
    out: *mut LumenValue,
    argc: c_int,
    argv: *const LumenValue,
    _ud: *mut c_void,
) {
    sum_into(&LUA_ECHO, out, argc, argv);
}

unsafe extern "C" fn candela_sum(
    out: *mut LumenValue,
    argc: c_int,
    argv: *const LumenValue,
    _ud: *mut c_void,
) {
    sum_into(&CANDELA_ECHO, out, argc, argv);
}

/// Write an app whose markup loads `script_name`, and the script itself.
fn write_script_fixture(name: &str, script_name: &str, script: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!("lumen_expose_{name}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(
        dir.join("lumen.toml"),
        "[app]\nentry = \"main.lmn\"\n\n[mcp]\nport = 0\n",
    )
    .unwrap();
    let markup = format!(
        "<root>\n  <label id=\"lbl\" text=\"hi\" />\n  <script src=\"{script_name}\" />\n</root>\n"
    );
    std::fs::write(dir.join("src").join("main.lmn"), markup).unwrap();
    std::fs::write(dir.join("src").join(script_name), script).unwrap();
    dir
}

/// Register every `(name, arity, func)` on `dir`'s app and drive it
/// headlessly.
fn run_exposed_many(dir: &std::path::Path, funcs: &[(&str, u32, LumenFn)]) {
    let _isolated = isolate();
    let cdir = CString::new(dir.to_str().unwrap()).unwrap();
    let handle = unsafe { lumen_app_new(cdir.as_ptr()) };
    assert!(!handle.is_null(), "app must construct: {}", last_error());
    for (name, arity, func) in funcs {
        let cname = CString::new(*name).unwrap();
        assert_eq!(
            unsafe {
                lumen_app_expose(
                    handle,
                    cname.as_ptr(),
                    *arity,
                    Some(*func),
                    std::ptr::null_mut(),
                )
            },
            LumenStatus::Ok,
            "expose should succeed: {}",
            last_error()
        );
    }
    assert_eq!(
        unsafe { lumen_app_run_headless(handle, 3) },
        LumenStatus::Ok,
        "headless run should succeed: {}",
        last_error()
    );
}

/// Register `func` under `name` with arity 2 and drive the app headlessly.
fn run_exposed(dir: &std::path::Path, name: &str, func: LumenFn) {
    run_exposed_many(dir, &[(name, 2, func)]);
}

#[test]
fn exposed_fn_is_callable_from_rhai() {
    RHAI_ECHO.store(i64::MIN, Ordering::SeqCst);
    let dir = write_script_fixture(
        "rhai",
        "main.rhai",
        "fn on_start() {\n    let a = native_sum(20, 22);\n    native_sum(a, 1);\n}\n",
    );
    run_exposed(&dir, "native_sum", rhai_sum);
    assert_eq!(
        RHAI_ECHO.load(Ordering::SeqCst),
        42,
        "the second call must receive the first call's return value"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn exposed_fn_is_callable_from_lua() {
    LUA_ECHO.store(i64::MIN, Ordering::SeqCst);
    let dir = write_script_fixture(
        "lua",
        "main.lua",
        "function on_start()\n    local a = native_sum(20, 22)\n    native_sum(a, 1)\nend\n",
    );
    run_exposed(&dir, "native_sum", lua_sum);
    assert_eq!(
        LUA_ECHO.load(Ordering::SeqCst),
        42,
        "the second call must receive the first call's return value"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn exposed_fn_is_callable_from_candela() {
    CANDELA_ECHO.store(i64::MIN, Ordering::SeqCst);
    // candela resolves host calls through a declared block, so the script
    // declares the exposed function and calls it under the `native` namespace.
    let dir = write_script_fixture(
        "candela",
        "main.cdl",
        "host \"native\" {\n    fn native_sum(...) -> any;\n}\n\n\
         fn on_start() {\n    let a = native::native_sum(20, 22);\n    \
         native::native_sum(a as int, 1);\n}\n\nfn main() {}\n",
    );
    run_exposed(&dir, "native_sum", candela_sum);
    assert_eq!(
        CANDELA_ECHO.load(Ordering::SeqCst),
        42,
        "the second call must receive the first call's return value"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

// -- Every value kind through the out-parameter ----------------------------
//
// One callback writes a value of a requested kind through `out`; a second
// callback receives what the script made of it and records a description.
// Between them the pair covers each `LumenKind` the marshaling handles,
// plus the "callback leaves `out` untouched" case, which must reach the
// script as unit.

/// Description of each value the receiving callback saw, in call order.
static OBSERVED: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Allocate a NUL-terminated copy of `s` for the rest of the process.
///
/// Lumen reads the value the callback wrote after the callback returns, so
/// a pointer into the callback's own frame would dangle. A test-lifetime
/// allocation is the smallest thing that honours the contract.
fn leak_cstr(s: &str) -> *const c_char {
    CString::new(s).unwrap().into_raw()
}

fn int_value(i: i64) -> LumenValue {
    LumenValue {
        kind: LumenKind::Int,
        as_: LumenValueData { integer: i },
    }
}

fn str_value(s: &str) -> LumenValue {
    LumenValue {
        kind: LumenKind::String,
        as_: LumenValueData {
            string: leak_cstr(s),
        },
    }
}

/// Write a value of the kind named by the first argument through `out`.
unsafe extern "C" fn make_kind(
    out: *mut LumenValue,
    argc: c_int,
    argv: *const LumenValue,
    _ud: *mut c_void,
) {
    let code = args_of(argc, argv)
        .first()
        .map(|v| unsafe { v.as_.integer })
        .unwrap_or(-1);
    let value = match code {
        0 => LumenValue {
            kind: LumenKind::Nil,
            as_: LumenValueData { integer: 0 },
        },
        1 => LumenValue {
            kind: LumenKind::Bool,
            as_: LumenValueData { boolean: 1 },
        },
        2 => int_value(7),
        3 => LumenValue {
            kind: LumenKind::Float,
            as_: LumenValueData { float_: 1.5 },
        },
        4 => str_value("lumen"),
        5 => {
            let items: &'static [LumenValue; 2] =
                Box::leak(Box::new([int_value(7), str_value("lumen")]));
            LumenValue {
                kind: LumenKind::Array,
                as_: LumenValueData {
                    array: LumenArrayView {
                        items: items.as_ptr(),
                        len: items.len(),
                    },
                },
            }
        }
        _ => {
            let entries: &'static [LumenMapEntry; 1] = Box::leak(Box::new([LumenMapEntry {
                key: leak_cstr("n"),
                value: int_value(9),
            }]));
            LumenValue {
                kind: LumenKind::Map,
                as_: LumenValueData {
                    map: LumenMapView {
                        entries: entries.as_ptr(),
                        len: entries.len(),
                    },
                },
            }
        }
    };
    unsafe { *out = value };
}

/// Describe the first argument of a call, for a test to compare against.
fn describe_first(argc: c_int, argv: *const LumenValue) -> String {
    match args_of(argc, argv).first() {
        None => "missing".to_owned(),
        Some(v) => unsafe {
            match v.kind {
                LumenKind::Nil => "nil".to_owned(),
                LumenKind::Bool => format!("bool:{}", v.as_.boolean != 0),
                LumenKind::Int => format!("int:{}", v.as_.integer),
                LumenKind::Float => format!("float:{}", v.as_.float_),
                LumenKind::String => {
                    format!("str:{}", CStr::from_ptr(v.as_.string).to_string_lossy())
                }
                LumenKind::Array => "array".to_owned(),
                LumenKind::Map => "map".to_owned(),
            }
        },
    }
}

/// Record a description of the first argument, and deliberately leave
/// `out` alone: the caller must see unit.
unsafe extern "C" fn take_value(
    _out: *mut LumenValue,
    argc: c_int,
    argv: *const LumenValue,
    _ud: *mut c_void,
) {
    OBSERVED.lock().unwrap().push(describe_first(argc, argv));
}

#[test]
fn exposed_callback_round_trips_every_value_kind() {
    OBSERVED.lock().unwrap().clear();
    let dir = write_script_fixture(
        "kinds",
        "main.rhai",
        "fn on_start() {\n\
        \x20   native_take(native_make(0));\n\
        \x20   native_take(native_make(1));\n\
        \x20   native_take(native_make(2));\n\
        \x20   native_take(native_make(3));\n\
        \x20   native_take(native_make(4));\n\
        \x20   let arr = native_make(5);\n\
        \x20   native_take(arr[0]);\n\
        \x20   native_take(arr[1]);\n\
        \x20   let m = native_make(6);\n\
        \x20   native_take(m.n);\n\
        \x20   native_take(type_of(native_take(2)));\n\
        }\n",
    );
    run_exposed_many(
        &dir,
        &[
            ("native_make", 1, make_kind),
            ("native_take", 1, take_value),
        ],
    );
    let observed = OBSERVED.lock().unwrap().clone();
    assert_eq!(
        observed,
        vec![
            "nil",
            "bool:true",
            "int:7",
            "float:1.5",
            "str:lumen",
            "int:7",
            "str:lumen",
            "int:9",
            // The inner `native_take` left `out` untouched, so the script
            // saw unit; the outer call reports what its type was.
            "int:2",
            "str:()",
        ],
        "each kind must survive the trip out through `out` and back as an argument"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn app_free_on_unrun_handle_is_safe() {
    let _isolated = isolate();
    let dir = write_fixture("freed");
    let cdir = CString::new(dir.to_str().unwrap()).unwrap();
    let handle = unsafe { lumen_app_new(cdir.as_ptr()) };
    assert!(!handle.is_null());
    unsafe { lumen_app_free(handle) };
    let _ = std::fs::remove_dir_all(&dir);
}

// -- Wider callbacks, and a map coming back into each language --------------

/// The arguments a wide callback was handed, rendered in order.
static WIDE: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// What the map test's callback read. Its own slot, because the tests here run
/// in parallel and only the app run itself is serialized.
static MAP_SEEN: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// The `take_value` of the map test, writing to that test's own slot.
unsafe extern "C" fn take_into_map_seen(
    _out: *mut LumenValue,
    argc: c_int,
    argv: *const LumenValue,
    _ud: *mut c_void,
) {
    MAP_SEEN.lock().unwrap().push(describe_first(argc, argv));
}

/// Record every argument, so a call that drops or reorders one is visible.
unsafe extern "C" fn record_all(
    out: *mut LumenValue,
    argc: c_int,
    argv: *const LumenValue,
    _ud: *mut c_void,
) {
    let rendered: Vec<String> = args_of(argc, argv)
        .iter()
        .map(|v| unsafe {
            match v.kind {
                LumenKind::Int => format!("{}", v.as_.integer),
                LumenKind::String => CStr::from_ptr(v.as_.string).to_string_lossy().into_owned(),
                LumenKind::Bool => format!("{}", v.as_.boolean != 0),
                other => format!("{other:?}"),
            }
        })
        .collect();
    WIDE.lock().unwrap().push(rendered.join(","));
    unsafe { *out = int_value(rendered.len() as i64) };
}

/// An exposed callback takes more arguments than the old command channel did.
///
/// That channel capped at four. Eight is the arity Rhai binds a variadic
/// signature up to, so it is the widest call the C ABI has to carry.
#[test]
fn an_exposed_callback_takes_eight_arguments() {
    WIDE.lock().unwrap().clear();
    let dir = write_script_fixture(
        "wide",
        "main.rhai",
        "fn on_start() {\n    native_wide(1, 2, 3, 4, 5, 6, 7, 8);\n}\n",
    );
    run_exposed_many(&dir, &[("native_wide", 8, record_all)]);

    assert_eq!(
        WIDE.lock().unwrap().as_slice(),
        ["1,2,3,4,5,6,7,8".to_owned()],
        "every argument arrives, in order"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A map written through `out` is read back as a map by each language.
///
/// `native_make(6)` returns a one-entry map. Each script reads the entry and
/// feeds it to `native_take`, so what is asserted is the value the script got
/// out of the map rather than the fact that a map arrived.
#[test]
fn an_exposed_callback_returns_a_map_every_language_reads() {
    for (name, script_name, script) in [
        (
            "map_rhai",
            "main.rhai",
            "fn on_start() {\n    let m = native_make(6);\n    native_take(m.n);\n}\n".to_owned(),
        ),
        (
            "map_lua",
            "main.lua",
            "function on_start()\n    local m = native_make(6)\n    native_take(m.n)\nend\n"
                .to_owned(),
        ),
        (
            "map_candela",
            "main.cdl",
            // candela reaches an exposed function through the `native`
            // namespace, and a map arrives as a dynamic value it downcasts.
            "host \"native\" {\n    fn make(...) -> any;\n    fn take(...) -> any;\n}\n\
             fn on_start() {\n    let m = native::make(6) as {string: any};\n    native::take(m[\"n\"]);\n}\n\
             fn main() {}\n"
                .to_owned(),
        ),
    ] {
        MAP_SEEN.lock().unwrap().clear();
        let dir = write_script_fixture(name, script_name, &script);
        let exported = if script_name == "main.cdl" {
            [
                ("make", 1, make_kind as LumenFn),
                ("take", 1, take_into_map_seen),
            ]
        } else {
            [
                ("native_make", 1, make_kind as LumenFn),
                ("native_take", 1, take_into_map_seen),
            ]
        };
        run_exposed_many(&dir, &exported);

        assert_eq!(
            MAP_SEEN.lock().unwrap().as_slice(),
            ["int:9".to_owned()],
            "{name}: the script read the map entry the callback wrote"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// The artifact constructor takes prebuilt bytes and no plugin chain: the
/// chain ran at build time, so the handle carries none.
#[test]
fn app_new_from_lmna_accepts_prebuilt_bytes() {
    let _guard = isolate();
    let dir = write_fixture("from_lmna");
    let compiled = lumenc::compile_app(&dir).unwrap();
    let bytes = lumenc::artifact::serialize(&compiled).unwrap();
    let base = CString::new(dir.to_str().unwrap()).unwrap();
    let app = unsafe { lumen::lumen_app_new_from_lmna(bytes.as_ptr(), bytes.len(), base.as_ptr()) };
    assert!(!app.is_null(), "{}", last_error());
    let status = unsafe { lumen_app_run_headless(app, 1) };
    assert_eq!(status, LumenStatus::Ok, "{}", last_error());
}

/// The `[[plugins]]` chain resolves inside `lumen_app_new`, beside the
/// directory validation, so a bad declaration is refused at construction:
/// no window, no frame loop, and both run entry points are already safe.
#[test]
fn app_new_rejects_a_bad_plugin_declaration() {
    let _guard = isolate();
    let dir = write_fixture("bad_plugin_decl");
    std::fs::write(
        dir.join("lumen.toml"),
        "[mcp]\nport = 0\n\n[[plugins]]\nname = \"x\"\ngit = \"https://example.com\"\n",
    )
    .unwrap();
    let c_dir = CString::new(dir.to_str().unwrap()).unwrap();
    let app = unsafe { lumen_app_new(c_dir.as_ptr()) };
    assert!(app.is_null());
    assert!(
        last_error().contains("not supported yet"),
        "{}",
        last_error()
    );
}

/// The library resolves nothing in the registry, so a `[[plugins]]` entry
/// only the registry can supply, with no copy `lumenc package` staged beside
/// the app, is refused at construction, naming the plugin and the fix, rather
/// than sending a run from source to the network.
#[test]
fn app_new_refuses_a_registry_plugin() {
    let _guard = isolate();
    let dir = write_fixture("registry_plugin_decl");
    std::fs::write(
        dir.join("lumen.toml"),
        "[mcp]\nport = 0\n\n[[plugins]]\nname = \"markdown\"\nversion = \"1.2\"\n",
    )
    .unwrap();
    let c_dir = CString::new(dir.to_str().unwrap()).unwrap();
    let app = unsafe { lumen_app_new(c_dir.as_ptr()) };
    assert!(app.is_null());
    let error = last_error();
    assert!(
        error.contains("plugin 'markdown' comes from the registry")
            && error.contains("lumenc package"),
        "{error}"
    );
}

// -- The app's own window (ABI 0.16) ---------------------------------------

/// What the window test's callbacks saw, in call order.
static WINDOW_LOG: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Called from the script's `on_start`: exercise the window entry points'
/// argument checks, ask for a new size, and close the window.
unsafe extern "C" fn native_close(
    _out: *mut LumenValue,
    _argc: c_int,
    _argv: *const LumenValue,
    _ud: *mut c_void,
) {
    use lumen::{
        LUMEN_WINDOW_CURRENT, lumen_window_close, lumen_window_dpr, lumen_window_set_size,
        lumen_window_set_title, lumen_window_size, lumen_window_title,
    };
    let mut log = WINDOW_LOG.lock().unwrap();
    let (mut w, mut h) = (0.0f32, 0.0f32);
    let mut dpr = 0.0f32;
    let mut len = 0usize;
    unsafe {
        log.push(format!(
            "bad size {:?}",
            lumen_window_set_size(LUMEN_WINDOW_CURRENT, 0.0, 480.0)
        ));
        log.push(format!(
            "no such window {:?}",
            lumen_window_title(u64::MAX, std::ptr::null_mut(), 0, &mut len)
        ));
        log.push(format!(
            "null out {:?}",
            lumen_window_size(LUMEN_WINDOW_CURRENT, std::ptr::null_mut(), &mut h)
        ));
        log.push(format!(
            "size {:?}",
            lumen_window_size(LUMEN_WINDOW_CURRENT, &mut w, &mut h)
        ));
        log.push(format!(
            "dpr {:?}",
            lumen_window_dpr(LUMEN_WINDOW_CURRENT, &mut dpr)
        ));
        log.push(format!(
            "set size {:?}",
            lumen_window_set_size(LUMEN_WINDOW_CURRENT, 640.0, 480.0)
        ));
        log.push(format!(
            "set title {:?}",
            lumen_window_set_title(LUMEN_WINDOW_CURRENT, c"Docs".as_ptr())
        ));
        log.push(format!(
            "close {:?}",
            lumen_window_close(LUMEN_WINDOW_CURRENT)
        ));
    }
}

/// Called from the script's `on_start`: quit the app.
unsafe extern "C" fn native_quit(
    _out: *mut LumenValue,
    _argc: c_int,
    _argv: *const LumenValue,
    _ud: *mut c_void,
) {
    let status = lumen::lumen_app_quit();
    WINDOW_LOG.lock().unwrap().push(format!("quit {status:?}"));
}

/// A close hook that records each call with the size and title the window
/// has.
fn record_hook() {
    let (mut w, mut h) = (0.0f32, 0.0f32);
    unsafe { lumen::lumen_window_size(lumen::LUMEN_WINDOW_CURRENT, &mut w, &mut h) };
    let mut buf = [0 as c_char; 64];
    let mut len = 0usize;
    let status = unsafe {
        lumen::lumen_window_title(
            lumen::LUMEN_WINDOW_CURRENT,
            buf.as_mut_ptr(),
            buf.len(),
            &mut len,
        )
    };
    assert_eq!(status, LumenStatus::Ok);
    let title = unsafe { CStr::from_ptr(buf.as_ptr()) }.to_string_lossy();
    assert_eq!(title.len(), len);
    WINDOW_LOG
        .lock()
        .unwrap()
        .push(format!("hook {w}x{h} {title:?}"));
}

extern "C" fn record_and_veto(_ud: *mut c_void) -> c_int {
    record_hook();
    0
}

extern "C" fn record_and_allow(_ud: *mut c_void) -> c_int {
    record_hook();
    1
}

/// Run a rhai app whose `on_start` calls the native `func`, with `hook` as
/// the close hook, and return what the callbacks logged.
fn run_window_app(name: &str, func: LumenFn, hook: LumenCloseFn) -> Vec<String> {
    let _isolated = isolate();
    WINDOW_LOG.lock().unwrap().clear();
    let dir = write_script_fixture(name, "main.rhai", "fn on_start() {\n    native();\n}\n");
    let cdir = CString::new(dir.to_str().unwrap()).unwrap();
    let handle = unsafe { lumen_app_new(cdir.as_ptr()) };
    assert!(!handle.is_null(), "app must construct: {}", last_error());
    let native = CString::new("native").unwrap();
    assert_eq!(
        unsafe { lumen_app_expose(handle, native.as_ptr(), 0, Some(func), std::ptr::null_mut()) },
        LumenStatus::Ok
    );
    assert_eq!(
        unsafe { lumen_app_on_close(handle, Some(hook), std::ptr::null_mut()) },
        LumenStatus::Ok
    );
    assert_eq!(
        unsafe { lumen_app_run_headless(handle, 10) },
        LumenStatus::Ok,
        "headless run should succeed: {}",
        last_error()
    );
    let _ = std::fs::remove_dir_all(&dir);
    WINDOW_LOG.lock().unwrap().clone()
}

#[test]
fn window_close_runs_the_close_hook_which_can_veto() {
    let log = run_window_app("window_close", native_close, record_and_veto);
    assert_eq!(
        log,
        [
            "bad size ErrBadArg",
            "no such window ErrInvalidHandle",
            "null out ErrBadArg",
            "size Ok",
            "dpr Ok",
            "set size Ok",
            "set title Ok",
            "close Ok",
            // The hook sees the size and title the window took on the tick
            // that asked for them, and vetoes; the run goes on to its end.
            "hook 640x480 \"Docs\"",
        ],
    );
}

#[test]
fn app_quit_runs_the_close_hook() {
    let log = run_window_app("app_quit", native_quit, record_and_allow);
    // The window is titled after the app's directory.
    let title = format!("lumen_expose_app_quit_{}", std::process::id());
    assert_eq!(
        log,
        ["quit Ok".to_string(), format!("hook 800x600 {title:?}")]
    );
}

/// Every window entry point checks the handle first: one that names no
/// window of this app is refused with the call named in the error, and
/// nothing reaches the app.
#[test]
fn window_calls_refuse_a_handle_that_names_no_window() {
    use lumen::{
        lumen_window_close, lumen_window_dpr, lumen_window_set_size, lumen_window_set_title,
        lumen_window_size, lumen_window_title,
    };
    let bad = u64::MAX;
    let (mut w, mut h, mut dpr) = (0.0f32, 0.0f32, 0.0f32);
    let mut len = 0usize;
    let refused = |name: &str, status: LumenStatus| {
        assert_eq!(status, LumenStatus::ErrInvalidHandle, "{name}");
        let error = last_error();
        assert!(
            error.starts_with(&format!("{name}: no window with handle {bad}")),
            "{error}"
        );
    };
    unsafe {
        refused(
            "lumen_window_set_title",
            lumen_window_set_title(bad, c"Docs".as_ptr()),
        );
        refused(
            "lumen_window_title",
            lumen_window_title(bad, std::ptr::null_mut(), 0, &mut len),
        );
        refused(
            "lumen_window_set_size",
            lumen_window_set_size(bad, 640.0, 480.0),
        );
        refused("lumen_window_size", lumen_window_size(bad, &mut w, &mut h));
        refused("lumen_window_dpr", lumen_window_dpr(bad, &mut dpr));
        refused("lumen_window_close", lumen_window_close(bad));
    }
    assert_eq!((w, h, dpr, len), (0.0, 0.0, 0.0, 0), "no out was written");
}
