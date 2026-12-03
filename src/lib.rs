//! Lumen C-ABI surface.
//!
//! Opaque `LumenApp` plus a tagged `LumenValue` union let any language
//! with C interop embed Lumen. The app's script reaches across the ABI
//! through callbacks the embedder registers via `lumen_app_expose`.
//! No Rust panic escapes any `lumen_*` fn - every entry point wraps its
//! body in `catch_unwind` and stashes a UTF-8 message that
//! C callers read through `lumen_last_error`.
//!
//! ## W6.12 hardening
//!
//! - `user_data` no longer uses the `usize` stash trick. It now lives
//!   in [`UserData`], a `NonNull<c_void>` newtype with an explicit
//!   `unsafe impl Send + Sync` whose SAFETY comment names the
//!   embedder's contract.
//! - [`LumenStatus`] split from 5 variants into a richer error
//!   surface so C callers can branch on `ErrParse` vs `ErrCss` vs
//!   `ErrWindow` instead of one opaque `ErrRuntime`.
//! - [`LUMEN_ABI_VERSION`] + [`lumen_abi_version`] export a runtime
//!   ABI version `(major << 16) | (minor << 8) | patch`.
//! - [`lumen_last_error`] keeps its thread-local primary store but
//!   now falls back to a global `Mutex<Option<CString>>` when the
//!   thread has no error recorded. This trades a cheap lock for the
//!   common case where embedders call `lumen_app_run` on thread A
//!   and check the error on thread B.

#![allow(clippy::missing_safety_doc)]

// The linkage anchor for the `dynamic-engine` shape: naming the engine dylib
// is what puts `liblumen_engine` in this library's link graph, and with
// `-C prefer-dynamic` the engine crates below resolve into it instead of
// compiling in. See the feature note in Cargo.toml.
#[cfg(all(feature = "dynamic-engine", not(windows)))]
use lumen_engine as _;

use std::cell::RefCell;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::panic::AssertUnwindSafe;
use std::path::PathBuf;
use std::ptr::{self, NonNull};
use std::sync::Mutex;

use lumen_core::components::Color;
use lumen_core::property_store::{
    PropertyKey, PropertyValue, push_external_property, typed_property,
};
use lumen_core::signals::{push_external_array, push_external_clear};
use lumen_runtime::{RunError, RunOptions};
use lumen_script::{ScriptFn, ScriptValue};
use std::collections::HashMap;
use std::sync::Arc;

// ============================================================
// The Rust surface behind the shared library
// ============================================================

/// The Rust crates this library is built from, re-exported so a Rust program
/// can reach them through it.
///
/// A Rust app that links the engine dynamically has to name every Lumen type
/// through this one library. Depending on `lumen-core` (or any other piece)
/// as well would compile a second copy of it into the app, and the two copies
/// would be different types to the compiler and hold different globals - a
/// signal set through one would not be visible through the other. Reaching
/// everything through here keeps one copy, the one inside the shared library.
///
/// The Rust SDK (`lumenui`) is the intended reader; it re-exports what an app
/// author actually writes against, so app code names neither this module nor
/// the crates under it.
pub mod sdk {
    pub use bevy_ecs;
    pub use lumen_core;
    pub use lumen_os_clipboard;
    pub use lumen_os_dnd;
    pub use lumen_os_filedialog;
    pub use lumen_primitives;
    pub use lumen_runtime;
    pub use lumen_scene;
    pub use lumen_script;
    pub use lumen_widget;
    pub use lumen_widget_macros;
    #[cfg(feature = "embed-parser")]
    pub use lumenc;
}

// The candela host every compiled app runs, compiled into a library with no
// shared engine to open it beside: on Windows, where no engine dylib exists,
// and in a static bundle. Its constructor puts it on the module registry, so
// the loader answers an app's host the way it answers a compiled-in module.
// The `dynamic-engine` shape opens it from the modules archive instead.
#[cfg(not(feature = "dynamic-engine"))]
use lumen_candela as _;

// ============================================================
// ABI version
// ============================================================

/// Major ABI version. Bump on breaking layout/signature changes.
pub const LUMEN_ABI_MAJOR: u32 = 0;
/// Minor ABI version. Bump on additive changes (new exports, new variants at the end of enums).
///
/// 0.4 added the change-subscription surface: [`LumenWatchFn`] +
/// [`lumen_signal_watch`], a commit-fired signal-change callback wired
/// through the running app's [`PropertyStore`] dirty machinery (no
/// polling thread).
///
/// 0.5 added the graceful-shutdown hook: [`LumenCloseFn`] +
/// [`lumen_app_on_close`], a close callback that fires on the OS close
/// request (window button; Unix SIGINT/SIGTERM) *before* teardown and
/// can veto the close by returning 0.
///
/// 0.6 added file-based-pages navigation: `lumen_navigate`,
/// `lumen_navigate_back`, `lumen_navigate_forward`, and
/// `lumen_current_page`, writing the reserved `route.request` cell through
/// the shared `lumen_core::nav` bus (the same surface the script `page()`
/// builtin and the Rust SDK use).
///
/// 0.7 added the link-not-embed launcher seam: [`lumen_app_new_from_lmna`],
/// which builds a [`LumenApp`] from prebuilt LMNA artifact bytes with NO
/// parser. The thin `lumenc` launcher compiles source to LMNA bytes in-process
/// and hands them across this ABI to a dlopen'd liblumen, instead of
/// static-linking the runtime. `lumen_app_new(dir)` is unchanged (still parses
/// via the bundled parser). See `docs/design/link-not-embed.md`.
///
/// 0.8 added the dynamic DOM read side: [`LumenNode`], [`LumenNodeList`] +
/// [`lumen_nodelist_free`] / [`lumen_nodelist_get`], and the query +
/// traversal getters ([`lumen_query`], [`lumen_query_len`],
/// [`lumen_query_single`], [`lumen_get_by_id`], [`lumen_document`],
/// [`lumen_node_parent`] and siblings, [`lumen_node_children`],
/// [`lumen_node_closest`], [`lumen_node_valid`]). All read the process-shared
/// per-tick DOM snapshot; additive, so a minor bump.
///
/// 0.9 added the dynamic DOM write side + `window` / `document` / `history`:
/// [`lumen_node_set_attr`] / [`lumen_node_remove_attr`] /
/// [`lumen_node_set_text`], class-list edits
/// ([`lumen_node_class_add`] / `_remove` / `_toggle`), inline style
/// ([`lumen_node_set_style`] / [`lumen_node_remove_style`]), structure
/// (`lumen_node_spawn`, [`lumen_node_clone`], [`lumen_node_append`],
/// [`lumen_node_insert_before`], [`lumen_node_set_parent`],
/// [`lumen_node_replace_with`], [`lumen_node_remove`]), and the window /
/// history / document entry points ([`lumen_window_set_href`],
/// [`lumen_window_reload`], [`lumen_window_set_title`],
/// [`lumen_window_set_size`], [`lumen_window_dpr`], [`lumen_history_go`],
/// `lumen_document_spawn`). Mutations queue on the external DOM bus the
/// runtime drains each tick; additive, so a minor bump.
///
/// 0.10 added the dynamic DOM event side (phase 4): register a C callback +
/// user data against a node and event type with [`lumen_on`]
/// (capture-phase opt-in), unbind with [`lumen_off`]. The callback receives a
/// [`LumenEvent`] (scalar fields) plus accessor functions for the string
/// fields ([`lumen_event_type`], [`lumen_event_key`], [`lumen_event_value`])
/// and the propagation controls ([`lumen_event_prevent_default`],
/// [`lumen_event_stop_propagation`], [`lumen_event_stop_immediate_propagation`]).
/// The runtime invokes registered callbacks during capture -> target ->
/// bubble propagation; additive, so a minor bump.
///
/// 0.11 added the low-level introspection read side (phase 5): post-layout
/// geometry ([`lumen_node_rect`], [`lumen_node_content_rect`],
/// [`lumen_node_scroll`], [`lumen_node_is_visible`], [`lumen_node_z_index`]),
/// full computed style / attributes / inline style / component reads as
/// key-value buffers ([`lumen_node_computed_style`], [`lumen_node_attrs`],
/// [`lumen_node_inline_style`], [`lumen_node_component`]), class / component
/// name lists ([`lumen_node_classes`], [`lumen_node_components`]), tree
/// serialization ([`lumen_node_outer_markup`], [`lumen_dump_tree`]), entity
/// id ([`lumen_node_entity_id`]), and global state ([`lumen_pointer_state`],
/// [`lumen_frame_info`], [`lumen_signals_all`]), with the
/// [`lumen_kvlist_free`] / [`lumen_strlist_free`] / [`lumen_string_free`]
/// releasers. Additive, so a minor bump.
///
/// 0.12 added guarded markup injection (phase 6): read a node's children as
/// `.lmn`-ish text with [`lumen_node_inner_markup`], and replace them from a
/// markup fragment with [`lumen_node_set_inner_markup`]. The setter parses
/// through the injected front-end (present on the from-source run path, a
/// no-op on the precompiled-artifact path) and must not be fed untrusted
/// content. Additive, so a minor bump.
///
/// 0.13 unified the scalar signal surface into one typed family:
/// [`lumen_signal_set_str`] / [`lumen_signal_get_str`] join the existing
/// int64 / float64 / bool / color pairs, the older stringifying setters
/// and their string getter are removed, and the unread `LumenApp*` first
/// parameter is gone from every typed accessor and from
/// `lumen_signal_array_len` / `lumen_signal_array_get_field`. Kept
/// names changed arity, so embedders rebuild against the new header
/// rather than relinking.
///
/// 0.14 unified exposed-callback registration the same way: `LumenFn` is
/// now the out-parameter callback, [`lumen_app_expose`] takes it, and the
/// by-value callback type along with `lumen_app_expose_v2` are removed.
/// Existing callbacks change signature, so embedders rebuild against the
/// new header rather than relinking.
///
/// 0.15 added pointer data and pointer capture: [`LumenEvent`] gains the web
/// `PointerEvent` fields at its end (`pointer_id`, `pressure`,
/// `tangential_pressure`, `tilt_x` / `tilt_y`, `twist`, `width` / `height`,
/// `buttons`, `pointer_type`, `is_primary`), and
/// [`lumen_node_set_pointer_capture`] / [`lumen_node_release_pointer_capture`]
/// / [`lumen_node_has_pointer_capture`] join the node surface. The struct is
/// only ever read through the pointer the runtime hands a callback, and the
/// fields before the new ones keep their offsets, so a callback built against
/// 0.14 reads its fields unchanged; additive, so a minor bump.
///
/// 0.16 gave the window entry points a window: [`LumenWindow`] (the window
/// entity's packed bits, [`LUMEN_WINDOW_CURRENT`] for the current window) is
/// now the first parameter of [`lumen_window_set_title`],
/// [`lumen_window_set_size`] and [`lumen_window_dpr`], which until now
/// changed a cache the window never read and now change the window. Added
/// [`lumen_window_title`], [`lumen_window_size`], [`lumen_window_close`]
/// (close through the [`lumen_app_on_close`] veto path) and
/// [`lumen_app_quit`]. Kept names changed arity, so embedders rebuild against
/// the new header rather than relinking.
///
/// 0.17 reached the app's script functions and module events from C:
/// [`lumen_call`] calls any function in the script-function registry (a
/// module's, a portable builtin, the app's own) and writes an owned result
/// that [`lumen_value_free`] releases, and [`lumen_event_detail`] reads what a
/// module's custom event carries. An element-event callback bound with
/// [`lumen_on`] to a custom event's name receives it like a built-in event.
/// Additive, so a minor bump.
///
/// 0.18 reached physical keys and pointer lock: [`lumen_event_code`] reads a
/// key event's DOM `code`, [`LumenEvent`] gains `movement_x` / `movement_y`
/// at its end (the pointer's motion since its previous move, the raw device
/// motion under a lock), and [`lumen_node_request_pointer_lock`],
/// [`lumen_exit_pointer_lock`] and [`lumen_pointer_lock_element`] join the
/// node surface. The fields before the new ones keep their offsets; additive,
/// so a minor bump.
///
/// 0.19 told a notched wheel from a touchpad: [`LumenEvent`] gains
/// `delta_mode` at its end, the DOM `deltaMode` of the unit the wheel
/// reported in. Additive, so a minor bump.
///
/// 0.20 reached a drag's payload: [`lumen_event_types`] lists the MIME kinds
/// a drag event (`dragstart`, `dragenter`, `dragover`, `dragleave`, `drop`,
/// `dragend`) carries, [`lumen_event_data`] reads one of them, and
/// [`lumen_event_set_data`] adds one from a `dragstart` callback. Additive, so
/// a minor bump.
///
/// 0.21 reshaped the embedding surface around the page-script style the
/// Python and C++ SDKs share. Added: [`lumen_app_on_ready`] (once the tree
/// can be queried), timers ([`lumen_window_set_timeout`],
/// [`lumen_window_set_interval`], [`lumen_window_clear_timer`]),
/// [`lumen_signal_unwatch`], and [`lumen_signal_get_array`]. [`lumen_on`],
/// [`lumen_signal_watch`] and the timers take a [`LumenFreeFn`] that Lumen
/// calls once the callback can no longer run, and [`lumen_signal_watch`]
/// returns a token. Removed: `lumen_app_on_click` (bind `click` with
/// [`lumen_on`]), `lumen_navigate` (use [`lumen_window_set_href`]),
/// `lumen_node_spawn`, and `lumen_signal_array_len` /
/// `lumen_signal_array_get_field` (use [`lumen_signal_get_array`]). Renamed,
/// to the names the script hosts use: `lumen_navigate_back` /
/// `lumen_navigate_forward` to [`lumen_history_back`] /
/// [`lumen_history_forward`], `lumen_current_page` to
/// [`lumen_window_location_path`], and `lumen_document_spawn` to
/// [`lumen_document_create`]. The string and array signal getters now read
/// what the running app wrote, not only what the embedder pushed, and
/// [`lumen_app_run`] takes the headless run `lumenc run --headless` hands
/// it. Signatures changed, so embedders rebuild against the new header.
pub const LUMEN_ABI_MINOR: u32 = 21;
/// Patch ABI version. Bump on non-API metadata changes (docs, code, etc.).
pub const LUMEN_ABI_PATCH: u32 = 0;

/// Packed runtime ABI version `(major << 16) | (minor << 8) | patch`.
/// Mirrored in `lumen.h` as `LUMEN_API_VERSION`. Embedders compare at
/// runtime to refuse a header / shared-library mismatch.
pub const LUMEN_ABI_VERSION: u32 =
    (LUMEN_ABI_MAJOR << 16) | (LUMEN_ABI_MINOR << 8) | LUMEN_ABI_PATCH;

/// Returns the packed ABI version this library was compiled with.
/// Compare against `LUMEN_API_VERSION` from `lumen.h` at startup.
#[unsafe(no_mangle)]
pub extern "C" fn lumen_abi_version() -> u32 {
    LUMEN_ABI_VERSION
}

/// `lumen-artifact-format <N>`, NUL-terminated: the compiled-app format this
/// library reads. Kept in a static that [`lumen_artifact_format`] returns so
/// no link drops it.
static ARTIFACT_FORMAT: [u8; lumen_ir::format_marker::LIBRARY_MARKER.len()] =
    lumen_ir::format_marker::LIBRARY_MARKER;

/// The compiled-app format this library reads, as the NUL-terminated text
/// `lumen-artifact-format <N>`. The pointer is valid for the process
/// lifetime; do not free it.
///
/// `lumenc` finds the same text by scanning the file, which works for a
/// library built for another platform, and refuses to pair an app with a
/// library that reads another format. An embedder that hands
/// [`lumen_app_new_from_lmna`] artifact bytes compares it the same way.
#[unsafe(no_mangle)]
pub extern "C" fn lumen_artifact_format() -> *const c_char {
    ARTIFACT_FORMAT.as_ptr().cast()
}

// ============================================================
// Value model
// ============================================================

/// Discriminant for [`LumenValue`].
#[repr(u32)]
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum LumenKind {
    /// Unit / null.
    Nil = 0,
    /// `int` 0/1 in [`LumenValueData::boolean`].
    Bool = 1,
    /// Signed 64-bit integer in [`LumenValueData::integer`].
    Int = 2,
    /// IEEE-754 double in [`LumenValueData::float_`].
    Float = 3,
    /// UTF-8, NUL-terminated, in [`LumenValueData::string`].
    String = 4,
    /// Heterogeneous array, see [`LumenArrayView`].
    Array = 5,
    /// Key->value map, see [`LumenMapView`].
    Map = 6,
}

/// Borrowed view of an array of [`LumenValue`]. Pointer must stay
/// valid for the duration of the call returning it.
#[repr(C)]
#[derive(Copy, Clone)]
pub struct LumenArrayView {
    /// Pointer to the first item; null when `len == 0`.
    pub items: *const LumenValue,
    /// Item count.
    pub len: usize,
}

/// Borrowed view of a map of [`LumenMapEntry`]. Pointer must stay
/// valid for the duration of the call returning it.
#[repr(C)]
#[derive(Copy, Clone)]
pub struct LumenMapView {
    /// Pointer to the first entry; null when `len == 0`.
    pub entries: *const LumenMapEntry,
    /// Entry count.
    pub len: usize,
}

/// Payload union for [`LumenValue`]. Read the field matching
/// [`LumenValue::kind`].
#[repr(C)]
#[derive(Copy, Clone)]
pub union LumenValueData {
    /// Boolean payload (0 = false, non-zero = true).
    pub boolean: c_int,
    /// 64-bit signed integer payload.
    pub integer: i64,
    /// 64-bit float payload.
    pub float_: f64,
    /// UTF-8, NUL-terminated string payload.
    pub string: *const c_char,
    /// Array payload.
    pub array: LumenArrayView,
    /// Map payload.
    pub map: LumenMapView,
}

/// One scalar / container value crossing the C ABI in either
/// direction. Always pass `kind` consistently with the populated
/// union field. Pointers are borrowed for the duration of the call;
/// Lumen copies before returning to the script.
#[repr(C)]
#[derive(Copy, Clone)]
pub struct LumenValue {
    /// Discriminant - which union field is valid.
    pub kind: LumenKind,
    /// Payload union.
    pub as_: LumenValueData,
}

/// One entry in a [`LumenMapView`]. `key` is UTF-8, NUL-terminated.
#[repr(C)]
#[derive(Copy, Clone)]
pub struct LumenMapEntry {
    /// UTF-8, NUL-terminated key.
    pub key: *const c_char,
    /// Value.
    pub value: LumenValue,
}

/// Return code for every `lumen_*` C function.
///
/// W6.12 split the legacy 5-variant enum into a richer surface so C
/// callers can distinguish "parse failure" from "asset failure" from
/// "window backend failure" without inspecting the [`lumen_last_error`]
/// string. Numeric values are stable; new variants append.
#[repr(u32)]
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum LumenStatus {
    /// Operation succeeded.
    Ok = 0,
    /// A path argument was missing or could not be resolved.
    ErrBadPath = 1,
    /// A non-path argument was missing or malformed.
    ErrBadArg = 2,
    /// Generic runtime error (legacy catch-all; new code should pick a
    /// more specific variant when possible).
    ErrRuntime = 3,
    /// Internal error (Rust panic caught at the boundary).
    ErrInternal = 4,
    /// HTML / template parse failure.
    ErrParse = 5,
    /// CSS parse / cascade failure.
    ErrCss = 6,
    /// Asset load / decode failure.
    ErrAsset = 7,
    /// Window backend (winit / wgpu surface) failure.
    ErrWindow = 8,
    /// Script compile / runtime failure.
    ErrScript = 9,
    /// Generic I/O error (filesystem, network).
    ErrIo = 10,
    /// `lumen_*` was called with a handle that does not belong to a
    /// live `LumenApp` (use-after-free / null after move).
    ErrInvalidHandle = 11,
    /// A passed value was syntactically valid but semantically wrong
    /// (e.g. a `kind`/payload mismatch on `LumenValue`).
    ErrInvalidValue = 12,
    /// A Rust panic occurred at the boundary. This is the code every
    /// export returns for a caught panic; the legacy `ErrInternal` (4) is
    /// a separate value and is no longer returned.
    ErrPanic = 13,
    /// A caller-provided output buffer was too small. The associated
    /// `out_len` out-parameter (where the export takes one) is set to the
    /// number of bytes required, including the trailing NUL. Introduced in
    /// ABI 0.3 for the string / array read-back accessors.
    ErrBufferTooSmall = 14,
}

/// Signature of an exposed callback. Register with [`lumen_app_expose`].
///
/// The result travels through the `out` pointer rather than a by-value
/// return. `LumenValue` is larger than the 16-byte register-pair
/// threshold, so returning it by value forces every non-Rust binding to
/// hand-encode the platform's aggregate-return (SysV `sret`) convention;
/// an out-parameter is expressible in `ctypes`, `libffi`, and every other
/// binding layer without target-specific code.
///
/// `out` is never null when Lumen invokes the callback, and points to a
/// single writable [`LumenValue`] that Lumen has zero-initialised to
/// `LumenKind::Nil`, so a callback that wants to return nil may leave it
/// untouched.
///
/// `argv` is borrowed for the duration of the call. Lumen reads `*out`
/// into a `Dynamic` once the callback returns, so any pointers the
/// written value carries must outlive the call rather than point into
/// the callback's own frame; static or heap storage the callback owns
/// works, a local buffer does not.
pub type LumenFn = unsafe extern "C" fn(
    out: *mut LumenValue,
    argc: c_int,
    argv: *const LumenValue,
    user_data: *mut c_void,
);

/// Ready callback (ABI 0.21). Registered with [`lumen_app_on_ready`];
/// invoked once, on the first tick the element tree can be queried, before
/// any input is handled. That is where an embedder binds its listeners and
/// fills its first lists.
///
/// Fires on the Lumen tick thread; `user_data` carries the same Send/Sync
/// contract as [`lumen_app_expose`]'s.
pub type LumenReadyFn = unsafe extern "C" fn(user_data: *mut c_void);

/// Release callback (ABI 0.21). Passed beside a callback whose lifetime Lumen
/// decides ([`lumen_on`], [`lumen_signal_watch`], the timers); Lumen calls it
/// with the same `user_data` exactly once, after the last call of that
/// callback has returned: when it is unbound, when a timeout has fired, or
/// when the timer is cleared. Never while the callback runs, so a callback
/// that unbinds itself is safe. A registration that fails releases at once,
/// before it returns. May be null when there is nothing to release.
///
/// Called on whichever thread drops the last reference: the thread that
/// unbinds, or the Lumen tick thread.
pub type LumenFreeFn = unsafe extern "C" fn(user_data: *mut c_void);

/// Timer callback (ABI 0.21). Registered with [`lumen_window_set_timeout`] or
/// [`lumen_window_set_interval`]; fires on the Lumen tick thread.
pub type LumenTimerFn = unsafe extern "C" fn(user_data: *mut c_void);

/// App-level close callback (ABI 0.5). Registered with
/// [`lumen_app_on_close`]; invoked once per close request - the window
/// close button, (Unix) the first SIGINT/SIGTERM, [`lumen_window_close`],
/// or [`lumen_app_quit`] - *before* the runtime tears anything down, so
/// embedders get a last chance to persist state.
///
/// Return nonzero to allow the close (the loop exits and `lumen_app_run`
/// returns), or 0 to veto it and keep the window open - mirroring the
/// script-side `on_close()` returning `false`. On Unix a second
/// SIGINT/SIGTERM bypasses the hook and exits immediately, so a vetoing
/// embedder cannot wedge shutdown.
///
/// Fires on the Lumen tick thread; `user_data` carries the same
/// Send/Sync contract as [`lumen_app_expose`]'s.
pub type LumenCloseFn = unsafe extern "C" fn(user_data: *mut c_void) -> c_int;

/// Signal-change subscription callback (ABI 0.4). Registered with
/// [`lumen_signal_watch`]; fires once per tick in which the watched
/// global signal's committed value changed (plus once on the first tick
/// the value is observed after the watch is registered).
///
/// `name` is the watched signal name (UTF-8, NUL-terminated). `value`
/// points to the new committed value, borrowed for the duration of the
/// call - Lumen frees it afterwards, so copy anything you keep. The
/// [`LumenValue`] mirrors the stored [`PropertyValue`]:
/// `Bool`->`LUMEN_BOOL`, `I64`->`LUMEN_INT`, `F64`->`LUMEN_FLOAT`,
/// `Str`->`LUMEN_STRING`, and `Color`->`LUMEN_INT` packed big-endian
/// `0xRRGGBBAA` (unpack channels with `(v>>24)&0xff` ... `v&0xff`). An
/// array signal arrives as a `LUMEN_ARRAY` of `LUMEN_MAP` rows, the shape
/// [`lumen_signal_get_array`] returns (ABI 0.21). Other variants (`Vec2`,
/// `Custom`) arrive as `LUMEN_NIL`.
///
/// Fires on the Lumen tick thread (same Send/Sync `user_data` contract as
/// [`lumen_app_expose`]). Delivery is per-tick coalesced: several mid-tick
/// writes collapse into a single callback carrying the final value, mirroring
/// [`PropertyStore`]'s own GObject-style notify semantics.
pub type LumenWatchFn =
    unsafe extern "C" fn(name: *const c_char, value: *const LumenValue, user_data: *mut c_void);

// ============================================================
// Opaque app handle
// ============================================================

/// Builder + handle for one embedded Lumen application. Construct
/// with `lumen_app_new`, populate with `lumen_app_expose` /
/// `lumen_app_set_*`, run with `lumen_app_run` (which consumes the
/// handle). If you decide not to run, `lumen_app_free` drops it.
pub struct LumenApp {
    dir: PathBuf,
    /// Prebuilt LMNA artifact bytes (link-not-embed launcher path). When
    /// `Some`, the app runs from these bytes with NO parser and `dir` is used
    /// only as the base directory for relative asset resolution. `None` is the
    /// classic from-source path where `dir` names an app directory the bundled
    /// parser reads. Set by [`lumen_app_new_from_lmna`]; `None` for
    /// [`lumen_app_new`].
    artifact_bytes: Option<Vec<u8>>,
    title: Option<String>,
    size: Option<(u32, u32)>,
    exposed: Vec<ExposedFn>,
    /// Ready hooks registered via [`lumen_app_on_ready`], in registration
    /// order.
    ready_handlers: Vec<(LumenReadyFn, UserData)>,
    /// App-level close hook registered via [`lumen_app_on_close`]. A
    /// second registration replaces the first.
    close_handler: Option<(LumenCloseFn, UserData)>,
    /// The app's `[[plugins]]` compiler-plugin chain, resolved eagerly in
    /// [`lumen_app_new`] beside the directory validation, so a bad
    /// declaration fails at construction time. `None` on the artifact path
    /// and in a no-parser build, where nothing compiles from source.
    compiler_plugins: Option<std::sync::Arc<dyn lumen_runtime::CompilerPlugins>>,
}

/// Embedder-supplied opaque pointer carried across the FFI to native
/// callbacks. A script host moves the wrapping closure across
/// threads, which requires `Send + Sync` - that bound is impossible
/// to satisfy generically for `*mut c_void`, so this newtype carries
/// an explicit unsafe impl with the contract spelled out in SAFETY.
///
/// `None` represents the documented "no user data" case (the embedder
/// passes `nullptr`); we never dereference it. `NonNull` makes the
/// non-null invariant a type-system rule rather than a runtime check.
#[derive(Copy, Clone)]
pub struct UserData(Option<NonNull<c_void>>);

impl UserData {
    /// Wrap a raw embedder pointer. `None` if `p` is null.
    pub fn from_raw(p: *mut c_void) -> Self {
        Self(NonNull::new(p))
    }

    /// Recover the raw pointer for the dispatcher call. Caller must
    /// uphold all of `NonNull::as_ptr`'s usual contracts.
    pub fn as_ptr(self) -> *mut c_void {
        match self.0 {
            Some(p) => p.as_ptr(),
            None => ptr::null_mut(),
        }
    }
}

// SAFETY:
//
// `UserData` wraps an `Option<NonNull<c_void>>`. The pointer itself
// is opaque to lumen and is only ever passed back to the embedder's
// own `LumenFn` callback. The embedder is contractually responsible
// for ensuring that whatever object lives behind the pointer is safe
// to read from the Lumen script thread (where the callback fires)
// AND from any thread the script may move the closure to.
//
// This is the same contract Qt's `QObject*` user-data fields and
// GLib's `gpointer user_data` carry. Documented in `lumen.h` and the
// LumenApp expose docstring.
//
// Concretely, `Send + Sync` here means:
//   - **Send**: it is sound to move a `UserData` between threads.
//     Moving the pointer doesn't dereference it; the embedder must
//     also ensure that the *referent* tolerates being read from
//     whichever thread the callback eventually runs on.
//   - **Sync**: shared references can cross thread boundaries. Same
//     rationale: lumen never dereferences the pointer.
unsafe impl Send for UserData {}
unsafe impl Sync for UserData {}

struct ExposedFn {
    name: String,
    fn_ptr: LumenFn,
    /// Embedder-supplied opaque pointer. See [`UserData`] for the
    /// Send/Sync rationale and embedder contract.
    user_data: UserData,
    arg_count: usize,
}

thread_local! {
    static LAST_ERROR: RefCell<Option<CString>> = const { RefCell::new(None) };
}

/// Global last-error fallback. Populated alongside the thread-local
/// store so callers that probe `lumen_last_error` on a thread that
/// did not raise the error still see *a* useful message. Documented
/// caveat: multi-threaded embedders can race on this slot; whoever
/// wrote last wins.
static GLOBAL_LAST_ERROR: Mutex<Option<CString>> = Mutex::new(None);

fn set_last_error(s: impl Into<String>) {
    let s = s.into();
    if let Ok(c) = CString::new(s.clone()) {
        LAST_ERROR.with(|cell| {
            *cell.borrow_mut() = Some(c.clone());
        });
        // Best-effort: a poisoned global mutex is recovered via
        // `into_inner_or` semantics (clone the inner Option out and
        // overwrite). The mutex contents are just a `CString`; a
        // panic in a previous critical section doesn't invalidate it.
        match GLOBAL_LAST_ERROR.lock() {
            Ok(mut g) => *g = Some(c),
            Err(poisoned) => {
                let mut g = poisoned.into_inner();
                *g = Some(c);
            }
        }
    }
}

fn catch<F>(f: F) -> LumenStatus
where
    F: FnOnce() -> LumenStatus,
{
    match std::panic::catch_unwind(AssertUnwindSafe(f)) {
        Ok(s) => s,
        Err(_) => {
            set_last_error("rust panic across FFI");
            LumenStatus::ErrPanic
        }
    }
}

/// Value-returning panic guard for C entry points that hand back a plain
/// scalar (a handle, a token) rather than a [`LumenStatus`]. On a caught
/// panic it records the error and returns `fallback`, so no unwind crosses
/// the ABI.
fn catch_val<T, F>(fallback: T, f: F) -> T
where
    F: FnOnce() -> T,
{
    match std::panic::catch_unwind(AssertUnwindSafe(f)) {
        Ok(v) => v,
        Err(_) => {
            set_last_error("rust panic across FFI");
            fallback
        }
    }
}

// ============================================================
// C entry points
// ============================================================

/// Allocate a new app rooted at `dir` (UTF-8, NUL-terminated). The
/// directory must exist and contain `lumen.toml` and/or `src/main.lmn`.
/// Returns null on error; call `lumen_last_error` for details.
///
/// ABI 0.3 made this validation eager: prior versions accepted any
/// path and only surfaced a bad directory later, inside
/// `lumen_app_run` (i.e. only after opening a window). The directory is
/// now `stat`-ed up front and its contents checked, so a bad app
/// directory fails at construction time with a null return.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_app_new(dir: *const c_char) -> *mut LumenApp {
    let r: Result<*mut LumenApp, String> = std::panic::catch_unwind(AssertUnwindSafe(|| {
        if dir.is_null() {
            return Err("null dir".to_string());
        }
        let s = match unsafe { CStr::from_ptr(dir) }.to_str() {
            Ok(s) => s,
            Err(_) => return Err("dir not utf-8".to_string()),
        };
        let path = PathBuf::from(s);
        // Eager directory validation (ABI 0.3). The doc promised this;
        // the implementation now delivers it.
        let meta = std::fs::metadata(&path)
            .map_err(|e| format!("lumen_app_new: cannot access app directory {s:?}: {e}"))?;
        if !meta.is_dir() {
            return Err(format!("lumen_app_new: {s:?} is not a directory"));
        }
        // An app is `lumen.toml` at its root with its code under `src/`.
        // Either one present is enough to treat this as an app directory; a
        // flat app, or a missing entry file, gets its own message from the
        // layout resolution (`lumen_runtime::app_layout`) at load, which says
        // more than this check can.
        if !path.join("lumen.toml").is_file() && !path.join("src").join("main.lmn").is_file() {
            return Err(format!(
                "lumen_app_new: app directory {s:?} contains neither lumen.toml nor src/main.lmn"
            ));
        }
        // The `[[plugins]]` chain loads as eagerly as the directory above and
        // fails the same way: a bad declaration is a bad app directory, and
        // surfacing it here beats surfacing it after a window opened.
        //
        // The library resolves nothing in the registry. `lumenc run` resolves
        // the app's registry plugins and names their directories in
        // `LUMEN_PLUGIN_DIR`; `lumenc package` stages them in the package. They
        // load from there, so the app never reaches the network for them. A
        // registry plugin found in neither is refused here, naming it.
        #[cfg(feature = "embed-parser")]
        let compiler_plugins = {
            let found = lumenc::plugin_host::registry_plugin_libraries(&path)
                .map_err(|e| format!("lumen_app_new: {e}"))?;
            Some(
                lumenc::plugin_host::compiler_plugins_for(&path, false, &found)
                    .map_err(|e| e.to_string())?,
            )
        };
        #[cfg(not(feature = "embed-parser"))]
        let compiler_plugins = None;
        Ok(Box::into_raw(Box::new(LumenApp {
            dir: path,
            artifact_bytes: None,
            title: None,
            size: None,
            exposed: Vec::new(),
            ready_handlers: Vec::new(),
            close_handler: None,
            compiler_plugins,
        })))
    }))
    .unwrap_or_else(|_| Err("panic in lumen_app_new".to_string()));
    match r {
        Ok(p) => p,
        Err(msg) => {
            set_last_error(msg);
            ptr::null_mut()
        }
    }
}

/// Allocate a new app from prebuilt LMNA artifact bytes (ABI 0.7). `data`
/// points to `len` bytes of a `lumenc`-compiled artifact (magic `LMNA`);
/// Lumen copies them in immediately, so the caller may free `data` as soon as
/// this returns. `base_dir` (UTF-8, NUL-terminated, or null) is the directory
/// relative asset paths in the artifact resolve against; null means the
/// current directory.
///
/// This is the link-not-embed launcher seam: the thin `lumenc` launcher
/// compiles source to LMNA bytes in-process (it has the parser) and hands them
/// here, so the runtime runs with NO parser and never touches a source file.
/// Contrast [`lumen_app_new`], which takes a source directory and parses via
/// the bundled parser.
///
/// Returns null on error (null/empty `data`, or `base_dir` not UTF-8); call
/// [`lumen_last_error`] for details. The artifact bytes themselves are
/// validated lazily at run time (`lumen_app_run` / `lumen_app_run_headless`),
/// where a bad magic / version surfaces as an error status.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_app_new_from_lmna(
    data: *const u8,
    len: usize,
    base_dir: *const c_char,
) -> *mut LumenApp {
    let r: Result<*mut LumenApp, String> = std::panic::catch_unwind(AssertUnwindSafe(|| {
        if data.is_null() || len == 0 {
            return Err("lumen_app_new_from_lmna: null or empty LMNA data".to_string());
        }
        // Copy the caller's bytes in immediately (the pointer is borrowed only
        // for this call).
        let bytes = unsafe { std::slice::from_raw_parts(data, len) }.to_vec();
        // Resolve the base dir for relative asset paths. Null -> ".".
        let dir = if base_dir.is_null() {
            PathBuf::from(".")
        } else {
            match unsafe { CStr::from_ptr(base_dir) }.to_str() {
                Ok(s) => PathBuf::from(s),
                Err(_) => return Err("lumen_app_new_from_lmna: base_dir not utf-8".to_string()),
            }
        };
        Ok(Box::into_raw(Box::new(LumenApp {
            dir,
            artifact_bytes: Some(bytes),
            title: None,
            size: None,
            exposed: Vec::new(),
            ready_handlers: Vec::new(),
            close_handler: None,
            compiler_plugins: None,
        })))
    }))
    .unwrap_or_else(|_| Err("panic in lumen_app_new_from_lmna".to_string()));
    match r {
        Ok(p) => p,
        Err(msg) => {
            set_last_error(msg);
            ptr::null_mut()
        }
    }
}

/// Expose a native callback to the app's script under `name`. `arg_count` is
/// the arity (0..=8 sensible); a host that dispatches on arity reads it, and
/// candela binds the call variadically. Pointers are stored by value; the embedder owns
/// `user_data` and must keep it valid until `lumen_app_run` returns.
///
/// `func` is a [`LumenFn`]: it writes its result through the `out` pointer
/// it receives as its first argument. See that type for the full contract.
///
/// Every script host the app runs gets the registration. A candela script
/// declares what it calls, so it reaches an exposed `now_ms` as
/// `native::now_ms()` after declaring `host "native" { fn now_ms(...) -> any; }`;
/// a host with global functions calls `now_ms()` directly.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_app_expose(
    app: *mut LumenApp,
    name: *const c_char,
    arg_count: u32,
    func: Option<LumenFn>,
    user_data: *mut c_void,
) -> LumenStatus {
    catch(|| {
        let Some(func) = func else {
            set_last_error("null fn");
            return LumenStatus::ErrBadArg;
        };
        if app.is_null() {
            set_last_error("null app");
            return LumenStatus::ErrInvalidHandle;
        }
        if name.is_null() {
            set_last_error("null name");
            return LumenStatus::ErrBadArg;
        }
        let app = unsafe { &mut *app };
        let name_str = match unsafe { CStr::from_ptr(name) }.to_str() {
            Ok(s) => s.to_owned(),
            Err(_) => {
                set_last_error("name not utf-8");
                return LumenStatus::ErrBadArg;
            }
        };
        app.exposed.push(ExposedFn {
            name: name_str,
            fn_ptr: func,
            user_data: UserData::from_raw(user_data),
            arg_count: arg_count as usize,
        });
        LumenStatus::Ok
    })
}

/// Register a ready hook (ABI 0.21).
///
/// `cb` fires once, on the Lumen tick thread, on the first tick the element
/// tree can be queried and before any input is handled: [`lumen_get_by_id`]
/// and [`lumen_query`] resolve inside it, and listeners bound there with
/// [`lumen_on`] hear the first click. Several hooks run in registration
/// order. Must be called before `lumen_app_run` / `lumen_app_run_headless`.
///
/// `user_data` carries the same Send/Sync contract as
/// [`lumen_app_expose`]'s and must stay valid until the run returns.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_app_on_ready(
    app: *mut LumenApp,
    cb: Option<LumenReadyFn>,
    user_data: *mut c_void,
) -> LumenStatus {
    catch(|| {
        let Some(cb) = cb else {
            set_last_error("lumen_app_on_ready: null callback");
            return LumenStatus::ErrBadArg;
        };
        if app.is_null() {
            set_last_error("lumen_app_on_ready: null app");
            return LumenStatus::ErrInvalidHandle;
        }
        let app = unsafe { &mut *app };
        app.ready_handlers.push((cb, UserData::from_raw(user_data)));
        LumenStatus::Ok
    })
}

/// Register an app-level close hook (ABI 0.5).
///
/// `cb` fires once per close request - the window close button, (Unix)
/// the first SIGINT/SIGTERM, [`lumen_window_close`], or [`lumen_app_quit`] -
/// on the Lumen tick thread, *before* the runtime tears down the window,
/// GPU state, or script host. Return nonzero to allow the close; return 0
/// to veto it and keep the window open (the hook fires again on the next
/// close request). A second registration **replaces** the first. Must be
/// called before `lumen_app_run`. Under `lumen_app_run_headless` the hook
/// fires only for [`lumen_window_close`] and [`lumen_app_quit`]: there is
/// no OS close request.
///
/// The native hook coexists with any script-side `on_close()` - both
/// observe the same close request, and either may veto it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_app_on_close(
    app: *mut LumenApp,
    cb: Option<LumenCloseFn>,
    user_data: *mut c_void,
) -> LumenStatus {
    catch(|| {
        let Some(cb) = cb else {
            set_last_error("lumen_app_on_close: null callback");
            return LumenStatus::ErrBadArg;
        };
        if app.is_null() {
            set_last_error("lumen_app_on_close: null app");
            return LumenStatus::ErrInvalidHandle;
        }
        let app = unsafe { &mut *app };
        app.close_handler = Some((cb, UserData::from_raw(user_data)));
        LumenStatus::Ok
    })
}

/// Calls an embedder's [`LumenFreeFn`] when dropped. Every callback whose
/// lifetime Lumen decides holds one, behind the same `Arc` the dispatcher
/// clones while it calls, so the release runs only after the last call has
/// returned.
struct Release {
    free: Option<LumenFreeFn>,
    user_data: UserData,
}

impl Drop for Release {
    fn drop(&mut self) {
        if let Some(free) = self.free {
            // SAFETY: the embedder handed this pair in together; Lumen calls
            // the release once, with the pointer it came with.
            unsafe { free(self.user_data.as_ptr()) };
        }
    }
}

/// Tokens for [`lumen_signal_watch`] and the timers. Starts at 1, so `0`
/// stays the "no token" answer for a bad argument.
fn next_token() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// Off token returned by [`lumen_signal_watch`]; pass to
/// [`lumen_signal_unwatch`] to stop watching.
pub type LumenWatchToken = u64;

/// One registered signal watcher.
struct Watcher {
    token: LumenWatchToken,
    cb: LumenWatchFn,
    release: Release,
}

/// What a watcher was last handed: a scalar cell or an array's rows.
#[derive(Clone)]
enum Watched {
    Scalar(PropertyValue),
    Rows(Vec<HashMap<String, String>>),
}

impl Watched {
    fn same(&self, other: &Watched) -> bool {
        match (self, other) {
            (Watched::Scalar(a), Watched::Scalar(b)) => a.eq_value(b),
            (Watched::Rows(a), Watched::Rows(b)) => a == b,
            _ => false,
        }
    }
}

/// Array-signal rows as the array of maps the C side reads.
fn rows_to_script(rows: Vec<HashMap<String, String>>) -> ScriptValue {
    ScriptValue::Array(
        rows.into_iter()
            .map(|row| {
                ScriptValue::Map(
                    row.into_iter()
                        .map(|(k, v)| (k, ScriptValue::Str(v)))
                        .collect(),
                )
            })
            .collect(),
    )
}

/// Process-wide signal-change subscription registry (ABI 0.4). Keyed on
/// the global signal name; each name may carry several watchers. Read
/// every tick by the dispatch system installed in [`build_run_options`],
/// mutated by [`lumen_signal_watch`] / [`lumen_signal_unwatch`] from any
/// thread.
type WatcherMap = HashMap<String, Vec<Arc<Watcher>>>;

static SIGNAL_WATCHERS: OnceLock<Mutex<WatcherMap>> = OnceLock::new();

fn signal_watchers() -> &'static Mutex<WatcherMap> {
    SIGNAL_WATCHERS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Subscribe to changes of the global signal `name` (ABI 0.4; a token and a
/// release since 0.21).
///
/// `cb` fires on the Lumen tick thread once per tick in which `name`'s
/// committed [`PropertyStore`] value changed, and once on the first tick
/// the watcher observes a value, so a fresh watcher learns the current
/// state. It is wired through the running app's [`PropertyStore`], not a
/// polling loop, and only fires while the app runs (`lumen_app_run` /
/// `lumen_app_run_headless`).
///
/// Registration is global and independent of any `LumenApp` handle, so it
/// may be called before or after the app is built, from any thread. Several
/// watchers on one name all fire. `user_data` carries the same Send/Sync
/// contract as [`lumen_app_expose`]'s; `free` (nullable) receives it once
/// [`lumen_signal_unwatch`] has removed the watcher and no call is running.
///
/// Returns the token [`lumen_signal_unwatch`] takes, or `0` when `cb` is
/// null or `name` is null / non-UTF-8 (the reason is in
/// [`lumen_last_error`]).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_signal_watch(
    name: *const c_char,
    cb: Option<LumenWatchFn>,
    user_data: *mut c_void,
    free: Option<LumenFreeFn>,
) -> LumenWatchToken {
    let release = Release {
        free,
        user_data: UserData::from_raw(user_data),
    };
    catch_val(0, move || {
        let Some(cb) = cb else {
            set_last_error("lumen_signal_watch: null callback");
            return 0;
        };
        let Some(n) = typed_signal_name(name) else {
            set_last_error("lumen_signal_watch: null or non-utf8 name");
            return 0;
        };
        let token = next_token();
        signal_watchers()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(n)
            .or_default()
            .push(Arc::new(Watcher { token, cb, release }));
        token
    })
}

/// Stop the watcher [`lumen_signal_watch`] returned `token` for (ABI 0.21).
/// Its release runs once no call of it is in flight. No-op for an unknown
/// token. Thread-safe; callable from inside the watcher itself.
#[unsafe(no_mangle)]
pub extern "C" fn lumen_signal_unwatch(token: LumenWatchToken) -> LumenStatus {
    catch(|| {
        // Taken out under the lock and dropped after it, so a release that
        // re-enters the registry cannot deadlock.
        let mut removed: Vec<Arc<Watcher>> = Vec::new();
        {
            let mut reg = signal_watchers().lock().unwrap_or_else(|e| e.into_inner());
            for list in reg.values_mut() {
                if let Some(i) = list.iter().position(|w| w.token == token) {
                    removed.push(list.remove(i));
                }
            }
            reg.retain(|_, list| !list.is_empty());
        }
        drop(removed);
        LumenStatus::Ok
    })
}

// ============================================================
// Timers (ABI 0.21).
//
// `window.set_timeout` / `window.set_interval` for embedders: a callback that
// fires on the tick thread after a delay, once or repeatedly. The registry is
// process-wide like the watchers, so a timer can be set before the app runs or
// from inside any callback; the system that fires it is installed by
// `build_run_options`.
// ============================================================

/// A timer handle returned by [`lumen_window_set_timeout`] and
/// [`lumen_window_set_interval`]; `0` means none.
pub type LumenTimer = u64;

/// What a timer calls.
struct TimerEntry {
    cb: LumenTimerFn,
    release: Release,
}

/// One pending timer.
struct TimerSlot {
    due: std::time::Instant,
    every: Option<std::time::Duration>,
    entry: Arc<TimerEntry>,
}

static TIMERS: OnceLock<Mutex<HashMap<LumenTimer, TimerSlot>>> = OnceLock::new();

fn timers() -> &'static Mutex<HashMap<LumenTimer, TimerSlot>> {
    TIMERS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn set_timer(
    ctx: &str,
    seconds: f64,
    repeat: bool,
    cb: Option<LumenTimerFn>,
    release: Release,
) -> LumenTimer {
    let Some(cb) = cb else {
        set_last_error(format!("{ctx}: null callback"));
        return 0;
    };
    if !seconds.is_finite() || seconds < 0.0 {
        set_last_error(format!("{ctx}: {seconds} is not a delay in seconds"));
        return 0;
    }
    let delay = std::time::Duration::from_secs_f64(seconds);
    let token = next_token();
    timers().lock().unwrap_or_else(|e| e.into_inner()).insert(
        token,
        TimerSlot {
            due: std::time::Instant::now() + delay,
            every: repeat.then_some(delay),
            entry: Arc::new(TimerEntry { cb, release }),
        },
    );
    token
}

/// Call `cb` once, `seconds` from now, on the Lumen tick thread (the web's
/// `setTimeout`; ABI 0.21). A delay of `0` fires on the next tick. Returns
/// the timer, or `0` for a null `cb` or a delay that is negative or not
/// finite (the reason is in [`lumen_last_error`]). `free` (nullable)
/// receives `user_data` once the timer has fired or been cleared.
/// Thread-safe; callable before the app runs.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_window_set_timeout(
    seconds: f64,
    cb: Option<LumenTimerFn>,
    user_data: *mut c_void,
    free: Option<LumenFreeFn>,
) -> LumenTimer {
    let release = Release {
        free,
        user_data: UserData::from_raw(user_data),
    };
    catch_val(0, move || {
        set_timer("lumen_window_set_timeout", seconds, false, cb, release)
    })
}

/// Call `cb` every `seconds`, on the Lumen tick thread, until the timer is
/// cleared (the web's `setInterval`; ABI 0.21). An interval of `0` fires on
/// every tick. Returns the timer, or `0` for a null `cb` or an interval that
/// is negative or not finite. `free` (nullable) receives `user_data` once the
/// timer has been cleared. Thread-safe; callable before the app runs.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_window_set_interval(
    seconds: f64,
    cb: Option<LumenTimerFn>,
    user_data: *mut c_void,
    free: Option<LumenFreeFn>,
) -> LumenTimer {
    let release = Release {
        free,
        user_data: UserData::from_raw(user_data),
    };
    catch_val(0, move || {
        set_timer("lumen_window_set_interval", seconds, true, cb, release)
    })
}

/// Cancel a timer (the web's `clearTimeout` / `clearInterval`; ABI 0.21). A
/// timer that already fired, was cleared, or is `0` is a no-op. Thread-safe;
/// callable from inside the timer's own callback.
#[unsafe(no_mangle)]
pub extern "C" fn lumen_window_clear_timer(timer: LumenTimer) -> LumenStatus {
    catch(|| {
        let removed = timers()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&timer);
        drop(removed);
        LumenStatus::Ok
    })
}

/// Fire every timer that is due, then ask the loop to wake for the next one.
/// Due timers fire in deadline order, ties by token; an interval is
/// rescheduled before its callback runs, so a callback that clears its own
/// timer sees it gone.
fn fire_native_timers(
    dom: Option<bevy_ecs::system::Res<lumen_core::node::AppDom>>,
    wake: Option<bevy_ecs::system::Res<lumen_core::tick::WakeDeadline>>,
) {
    let now = std::time::Instant::now();
    let mut due: Vec<(std::time::Instant, LumenTimer, Arc<TimerEntry>)> = Vec::new();
    {
        let mut reg = timers().lock().unwrap_or_else(|e| e.into_inner());
        if reg.is_empty() {
            return;
        }
        let mut finished: Vec<LumenTimer> = Vec::new();
        for (&token, slot) in reg.iter_mut() {
            if slot.due > now {
                continue;
            }
            due.push((slot.due, token, Arc::clone(&slot.entry)));
            match slot.every {
                Some(every) => slot.due = now + every,
                None => finished.push(token),
            }
        }
        for token in finished {
            reg.remove(&token);
        }
    }
    due.sort_by_key(|(at, token, _)| (*at, *token));
    if !due.is_empty() {
        let _dom = dom.as_deref().map(lumen_core::node::AppDom::enter);
        for (_, _, entry) in &due {
            // SAFETY: the embedder registered this pair together.
            unsafe { (entry.cb)(entry.release.user_data.as_ptr()) };
        }
    }
    drop(due);
    if let Some(wake) = wake {
        let next = timers()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .map(|slot| slot.due)
            .min();
        if let Some(next) = next {
            wake.request(next);
        }
    }
}

/// Materialise a stored [`PropertyValue`] into a borrowed [`LumenValue`]
/// for one watch callback. A `Str` payload's backing `CString` is stashed
/// in `keep` so its pointer stays live for the duration of the call;
/// `Color` is packed into a `LUMEN_INT` as big-endian `0xRRGGBBAA`.
fn property_to_lumen(v: &PropertyValue, keep: &mut Option<CString>) -> LumenValue {
    match v {
        PropertyValue::Bool(b) => LumenValue {
            kind: LumenKind::Bool,
            as_: LumenValueData {
                boolean: *b as c_int,
            },
        },
        PropertyValue::I64(n) => LumenValue {
            kind: LumenKind::Int,
            as_: LumenValueData { integer: *n },
        },
        PropertyValue::F64(n) => LumenValue {
            kind: LumenKind::Float,
            as_: LumenValueData { float_: *n },
        },
        PropertyValue::Str(s) => {
            let cs = CString::new(s.as_ref()).unwrap_or_default();
            let ptr = cs.as_ptr();
            *keep = Some(cs);
            LumenValue {
                kind: LumenKind::String,
                as_: LumenValueData { string: ptr },
            }
        }
        PropertyValue::Color(c) => {
            let [r, g, b, a] = c.to_rgba8();
            let packed = ((r as i64) << 24) | ((g as i64) << 16) | ((b as i64) << 8) | (a as i64);
            LumenValue {
                kind: LumenKind::Int,
                as_: LumenValueData { integer: packed },
            }
        }
        PropertyValue::Vec2(_) | PropertyValue::Custom(_) => LumenValue {
            kind: LumenKind::Nil,
            as_: LumenValueData { integer: 0 },
        },
    }
}

/// Override the window title (default: derived from `lumen.toml` or
/// the directory name).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_app_set_title(
    app: *mut LumenApp,
    title: *const c_char,
) -> LumenStatus {
    catch(|| {
        if app.is_null() {
            return LumenStatus::ErrInvalidHandle;
        }
        if title.is_null() {
            return LumenStatus::ErrBadArg;
        }
        let s = match unsafe { CStr::from_ptr(title) }.to_str() {
            Ok(s) => s,
            Err(_) => return LumenStatus::ErrBadArg,
        };
        unsafe { &mut *app }.title = Some(s.to_owned());
        LumenStatus::Ok
    })
}

/// Override the initial window size in logical pixels.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_app_set_size(app: *mut LumenApp, w: u32, h: u32) -> LumenStatus {
    catch(|| {
        if app.is_null() {
            return LumenStatus::ErrInvalidHandle;
        }
        unsafe { &mut *app }.size = Some((w, h));
        LumenStatus::Ok
    })
}

/// Drop the app handle without running. Safe to call on null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_app_free(app: *mut LumenApp) {
    if app.is_null() {
        return;
    }
    let _ = catch(|| {
        unsafe {
            drop(Box::from_raw(app));
        }
        LumenStatus::Ok
    });
}

/// Consume the app handle and enter the Lumen event loop. Blocks
/// until the window closes. After this returns, `app` is freed -
/// do not call `lumen_app_free` on the same pointer.
///
/// Started by `lumenc run <app> --headless`, the process carries the
/// `LUMEN_HEADLESS*` variables, and this renders offscreen with the tick
/// count, scale and size given there instead of opening a window.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_app_run(app: *mut LumenApp) -> LumenStatus {
    catch(|| {
        if app.is_null() {
            return LumenStatus::ErrInvalidHandle;
        }
        let app = unsafe { Box::from_raw(app) };
        run_inner(*app)
    })
}

/// Consume the app handle and drive `ticks` main-schedule ticks without
/// opening a window or GPU surface (ABI 0.3). After this returns, `app`
/// is freed - do not call `lumen_app_free` on the same pointer.
///
/// This is the headless / CI entry point: it builds the full app (same
/// plugin stack, scripts, and reactive bindings as `lumen_app_run`) and
/// calls `App::tick()` `ticks` times, then returns. Signal round-trips,
/// script execution, `<for>` / `<if>` reconciliation, and typed-property
/// draining all run; there is no windowing, no input source, and no
/// GPU-backed rendering. No input arrives, so listeners bound to pointer and
/// key events do not fire; ready hooks, timers and signal watchers do. Pass
/// `ticks = 0` to build-and-drop (validates the app loads).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_app_run_headless(app: *mut LumenApp, ticks: u32) -> LumenStatus {
    catch(|| {
        if app.is_null() {
            return LumenStatus::ErrInvalidHandle;
        }
        let app = unsafe { Box::from_raw(app) };
        run_headless_inner(*app, ticks)
    })
}

/// Last error message set by any `lumen_*` call on this thread.
/// Returns null if no error has been recorded on this thread AND no
/// error has been recorded globally. The pointer is valid until the
/// next `lumen_*` call on this thread that produces an error.
///
/// W6.12 added a global fallback: when the thread-local slot is
/// empty (the common multi-thread embedder mistake of writing on
/// thread A and reading on thread B), we return the most recent
/// error from any thread instead of null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_last_error() -> *const c_char {
    let tls = LAST_ERROR.with(|c| {
        c.borrow()
            .as_ref()
            .map(|s| s.as_ptr())
            .unwrap_or(ptr::null())
    });
    if !tls.is_null() {
        return tls;
    }
    lumen_last_error_global()
}

/// Returns the most recent error message recorded by any thread.
/// May return null if no error has ever been recorded. The returned
/// pointer is valid until the next `lumen_*` call anywhere in the
/// process that produces an error.
///
/// Distinguished from [`lumen_last_error`] for embedders that
/// explicitly want the global slot and don't want the TLS fallback.
#[unsafe(no_mangle)]
pub extern "C" fn lumen_last_error_global() -> *const c_char {
    // We cannot safely return a borrowed pointer out of the mutex
    // guard. Stash the CString in a separate thread-local "trampoline"
    // so the returned pointer outlives this function call.
    thread_local! {
        static GLOBAL_BUFFER: RefCell<Option<CString>> = const { RefCell::new(None) };
    }
    let snapshot: Option<CString> = match GLOBAL_LAST_ERROR.lock() {
        Ok(g) => g.clone(),
        Err(poisoned) => poisoned.into_inner().clone(),
    };
    GLOBAL_BUFFER.with(|cell| {
        *cell.borrow_mut() = snapshot;
        cell.borrow()
            .as_ref()
            .map(|s| s.as_ptr())
            .unwrap_or(ptr::null())
    })
}

// ============================================================
// Internal: script <-> LumenValue marshaling
// ============================================================

/// Translate the accumulated [`LumenApp`] configuration into a
/// [`RunOptions`], installing the exposed functions and the id-scoped native
/// click router. Shared by [`lumen_app_run`] (windowed) and
/// [`lumen_app_run_headless`].
fn build_run_options(app: LumenApp) -> RunOptions {
    let LumenApp {
        dir,
        artifact_bytes,
        title,
        size,
        exposed,
        ready_handlers,
        close_handler,
        compiler_plugins,
    } = app;

    // Two source shapes:
    //   - `artifact_bytes` present (link-not-embed launcher): run the prebuilt
    //     LMNA bytes with NO parser; `dir` is only the asset base directory.
    //   - otherwise (classic embed): inject the compiler's front-end so the
    //     runtime can parse markup / CSS from source.
    let mut opts = match artifact_bytes {
        Some(bytes) => RunOptions::new(&dir).with_artifact_bytes(bytes),
        // From-source embed path: inject the compiler's front-end so the
        // runtime can parse markup / CSS. Compiled only with `embed-parser`
        // (Part B): a trimmed static `--bundle` launcher drops lumenc and runs
        // prebuilt LMNA bytes only, so a from-source request without a parser
        // surfaces `RunError::ParserDisabled` at load.
        #[cfg(feature = "embed-parser")]
        None => RunOptions::new(&dir).with_parser(lumenc::default_parser()),
        #[cfg(not(feature = "embed-parser"))]
        None => RunOptions::new(&dir),
    };
    // The chain `lumen_app_new` resolved rides in with the parser.
    opts.compiler_plugins = compiler_plugins;
    if let Some(t) = title {
        opts.title = Some(t);
    }
    if let Some(sz) = size {
        opts.size = sz;
    }

    for ef in exposed {
        let ExposedFn {
            name,
            fn_ptr,
            user_data,
            arg_count,
        } = ef;
        opts = opts.with_native_fn(ScriptFn::value(
            name,
            arg_count,
            move |args: &[ScriptValue]| {
                // Hold temporary CStrings until the call returns so
                // any string arg pointers stay valid.
                let mut keep: Vec<CString> = Vec::new();
                let lvs: Vec<LumenValue> = args
                    .iter()
                    .map(|v| script_value_to_lumen(v, &mut keep))
                    .collect();
                // Zero-initialise the out slot to nil so a callback that
                // leaves it untouched returns unit.
                let mut out = LumenValue {
                    kind: LumenKind::Nil,
                    as_: LumenValueData { integer: 0 },
                };
                unsafe {
                    fn_ptr(
                        &mut out,
                        lvs.len() as c_int,
                        lvs.as_ptr(),
                        user_data.as_ptr(),
                    );
                }
                lumen_to_script_value(&out)
            },
        ));
    }

    // Ready hooks (ABI 0.21): once, on the first tick the tree is published,
    // before this tick's input becomes element events, so listeners bound
    // here hear the first click, and before the DOM commands are collected,
    // so what the hooks build shows on that tick.
    if !ready_handlers.is_empty() {
        opts = opts.with_app_hook(move |app| {
            use bevy_ecs::schedule::IntoScheduleConfigs;
            use lumen_core::node::AppDom;
            use lumen_core::prelude::{Res, TickStage};
            let mut pending = Some(ready_handlers);
            let ready = move |dom: Option<Res<AppDom>>| {
                if pending.is_none() {
                    return;
                }
                let _dom = dom.as_deref().map(AppDom::enter);
                if lumen_core::node::dom_index_snapshot().records().is_empty() {
                    return;
                }
                for (cb, ud) in pending.take().unwrap_or_default() {
                    // SAFETY: the embedder registered this pair together.
                    unsafe { cb(ud.as_ptr()) };
                }
            };
            app.add_systems(
                TickStage::Systems,
                ready
                    .after(lumen_scene::dom::build_dom_index)
                    .before(lumen_script::ScriptSet::DomInput)
                    .before(lumen_scene::dom::collect_dom_commands),
            );
        });
    }

    // Timers (ABI 0.21). The registry is process-wide; this fires what is
    // due, before the DOM commands are collected so a timer's edits show on
    // the tick it fires.
    opts = opts.with_app_hook(|app| {
        use bevy_ecs::schedule::IntoScheduleConfigs;
        use lumen_core::prelude::TickStage;
        app.add_systems(
            TickStage::Systems,
            fire_native_timers
                .after(lumen_scene::dom::build_dom_index)
                .before(lumen_scene::dom::collect_dom_commands),
        );
    });

    // App-level close hook (ABI 0.5). The window backend emits
    // `CloseRequest { vetoed: false, .. }` on a close request and runs
    // one veto tick before tearing anything down; this system observes
    // the request during that tick, calls the native hook, and - when
    // the hook returns 0 - writes `CloseRequest { vetoed: true, .. }` so the
    // backend keeps the window open (the same veto protocol app systems
    // and the script-side `on_close()` use). Reads the buffer through a
    // `MessageCursor` because the veto write needs `ResMut` access to
    // the same `Messages<CloseRequest>` resource.
    if let Some((close_cb, close_ud)) = close_handler {
        opts = opts.with_app_hook(move |app| {
            use bevy_ecs::message::{MessageCursor, Messages};
            use lumen_core::input::CloseRequest;
            use lumen_core::prelude::TickStage;
            let mut cursor = MessageCursor::<CloseRequest>::default();
            app.add_systems(
                TickStage::Systems,
                move |mut msgs: bevy_ecs::system::ResMut<Messages<CloseRequest>>| {
                    let requests: Vec<_> = cursor
                        .read(&msgs)
                        .filter(|ev| !ev.vetoed)
                        .map(|ev| (ev.window, ev.reason))
                        .collect();
                    let mut vetoes = Vec::new();
                    for (window, reason) in requests {
                        // The hook runs once per window asked to close; the
                        // `lumen_window_*` calls it makes with
                        // `LUMEN_WINDOW_CURRENT` answer for that window.
                        lumen_core::window_state::set_current(Some(window));
                        let allow = unsafe { close_cb(close_ud.as_ptr()) };
                        if allow == 0 {
                            vetoes.push((window, reason));
                        }
                    }
                    lumen_core::window_state::set_current(None);
                    for (window, reason) in vetoes {
                        msgs.write(CloseRequest {
                            window,
                            reason,
                            vetoed: true,
                        });
                    }
                },
            );
        });
    }

    // Signal-change subscription dispatch (ABI 0.4). One late-tick system
    // reads the committed `PropertyStore` (scalars) and `ArraySignals`
    // (arrays) and keeps, per watcher, what it last delivered, so a change is
    // any committed value that differs from that watcher's previous delivery
    // and a watcher added later still gets the current value once. Writes
    // made mid-tick collapse to the final value. Always installed; it returns
    // early when nothing is registered.
    opts = opts.with_app_hook(move |app| {
        use lumen_core::prelude::{PropertyKey, PropertyStore, Res, TickStage};
        use lumen_core::signals::ArraySignals;
        let mut last: HashMap<LumenWatchToken, Watched> = HashMap::new();
        app.add_systems(
            TickStage::A11ySync,
            move |store: Option<Res<PropertyStore>>, arrays: Option<Res<ArraySignals>>| {
                // Cloned out from under the registry lock, so a watcher that
                // watches or unwatches from its callback cannot deadlock.
                let mut fires: Vec<(CString, Watched, Arc<Watcher>)> = Vec::new();
                {
                    let reg = signal_watchers().lock().unwrap_or_else(|e| e.into_inner());
                    if reg.is_empty() {
                        last.clear();
                        return;
                    }
                    let live: std::collections::HashSet<LumenWatchToken> =
                        reg.values().flatten().map(|w| w.token).collect();
                    last.retain(|token, _| live.contains(token));
                    for (name, watchers) in reg.iter() {
                        let key = PropertyKey::Global(Arc::<str>::from(name.as_str()));
                        let current = match store.as_deref().and_then(|s| s.get(&key)) {
                            Some(value) => Watched::Scalar(value.clone()),
                            None => match arrays.as_deref().and_then(|a| a.get(name)) {
                                Some(rows) => Watched::Rows(rows.to_vec()),
                                None => continue,
                            },
                        };
                        let Ok(cname) = CString::new(name.as_str()) else {
                            continue;
                        };
                        for w in watchers {
                            if last.get(&w.token).is_none_or(|prev| !prev.same(&current)) {
                                last.insert(w.token, current.clone());
                                fires.push((cname.clone(), current.clone(), Arc::clone(w)));
                            }
                        }
                    }
                }
                for (cname, value, w) in fires {
                    let mut keep: Option<CString> = None;
                    let mut lv = match &value {
                        Watched::Scalar(v) => property_to_lumen(v, &mut keep),
                        Watched::Rows(rows) => owned_lumen_value(&rows_to_script(rows.clone())),
                    };
                    // SAFETY: the embedder registered this pair together.
                    unsafe { (w.cb)(cname.as_ptr(), &lv, w.release.user_data.as_ptr()) };
                    if matches!(value, Watched::Rows(_)) {
                        // SAFETY: built by `owned_lumen_value` just above.
                        unsafe { lumen_value_free(&mut lv) };
                    }
                }
            },
        );
    });

    // In-app array writes (a script's `signal_array_set`, a `<for>` an input
    // edits) reach the array read-back cache at the end of the tick, the way
    // the scalar mirror does, so `lumen_signal_get_array` sees them.
    opts = opts.with_app_hook(|app| {
        use bevy_ecs::schedule::IntoScheduleConfigs;
        use lumen_core::prelude::{Res, TickStage};
        use lumen_core::signals::{ArraySignals, clear_array_signal_changes};
        app.add_systems(
            TickStage::A11ySync,
            (|arrays: Option<Res<ArraySignals>>| {
                let Some(arrays) = arrays else {
                    return;
                };
                let mut changed = arrays.changed().peekable();
                if changed.peek().is_none() {
                    return;
                }
                let mut cache = array_signals().lock().unwrap_or_else(|e| e.into_inner());
                for name in changed {
                    let rows = arrays.get(name).map(<[_]>::to_vec).unwrap_or_default();
                    cache.insert(name.to_string(), rows);
                }
            })
            .before(clear_array_signal_changes),
        );
    });

    opts
}

fn run_inner(app: LumenApp) -> LumenStatus {
    // Started by `lumenc run <app> --headless`: render offscreen with the
    // options lumenc handed this process, as the Rust SDK's `App::run` does.
    let handoff = match lumen_runtime::app_kind::HeadlessHandoff::from_env() {
        Ok(h) => h,
        Err(e) => {
            set_last_error(e);
            return LumenStatus::ErrBadArg;
        }
    };
    let size = handoff.and_then(|h| h.size);
    let mut opts = build_run_options(app);
    let result = match handoff {
        Some(h) => {
            if let Some(size) = size {
                opts.size = size;
            }
            lumen_runtime::run_app_headless_rendered(
                opts,
                lumen_runtime::HeadlessOptions {
                    dpr: h.dpr.unwrap_or(1.0),
                    ticks: h.ticks,
                    ..Default::default()
                },
            )
        }
        None => lumen_runtime::run_app(opts),
    };
    match result {
        Ok(()) => LumenStatus::Ok,
        Err(e) => {
            set_last_error(format!("{e}"));
            classify_run_error(&e)
        }
    }
}

fn run_headless_inner(app: LumenApp, ticks: u32) -> LumenStatus {
    let opts = build_run_options(app);
    match lumen_runtime::run_app_headless(opts, ticks) {
        Ok(()) => LumenStatus::Ok,
        Err(e) => {
            set_last_error(format!("{e}"));
            classify_run_error(&e)
        }
    }
}

/// Map a [`RunError`] onto the richest [`LumenStatus`] variant.
///
/// One variant is matched outright rather than read: an app whose code is
/// still at its root reports the migration hint, and that hint names the
/// `.css` and `.lmn` files to move, which the text classifier below would
/// read as a stylesheet failure.
fn classify_run_error(e: &RunError) -> LumenStatus {
    match e {
        // The directory handed in is not an app directory this runtime can
        // resolve paths in.
        RunError::Layout(_) => LumenStatus::ErrBadPath,
        other => classify_runtime_error(&other.to_string()),
    }
}

/// Map a `lumenc` runtime error message onto the richest [`LumenStatus`]
/// variant we can identify. This is best-effort textual classification;
/// `lumenc::Error` doesn't carry a stable kind discriminant today.
/// W6.12 picked these prefixes by walking lumenc's error-construction
/// sites; new error kinds default to [`LumenStatus::ErrRuntime`].
fn classify_runtime_error(msg: &str) -> LumenStatus {
    let m = msg.to_ascii_lowercase();
    if m.contains("css") || m.contains("stylesheet") {
        LumenStatus::ErrCss
    } else if m.contains("parse") || m.contains("xml") || m.contains("html") {
        LumenStatus::ErrParse
    } else if m.contains("asset") || m.contains("decode") || m.contains("png") || m.contains("svg")
    {
        LumenStatus::ErrAsset
    } else if m.contains("window") || m.contains("winit") || m.contains("surface") {
        LumenStatus::ErrWindow
    } else if m.contains("script") {
        LumenStatus::ErrScript
    } else if m.contains("io") || m.contains("file") || m.contains("read") || m.contains("write") {
        LumenStatus::ErrIo
    } else {
        LumenStatus::ErrRuntime
    }
}

/// Borrow a script argument into a `LumenValue` for one callback dispatch.
/// Strings get a temporary `CString` stashed in `keep` so the C-side pointer
/// stays live for the duration of the FFI call.
///
/// Array and map arguments arrive as `LUMEN_NIL`: the C side reads borrowed
/// views, and building one would mean keeping a whole temporary tree alive
/// across the call. Return values carry both shapes (see
/// [`lumen_to_script_value`]).
fn script_value_to_lumen(v: &ScriptValue, keep: &mut Vec<CString>) -> LumenValue {
    match v {
        ScriptValue::I64(i) => LumenValue {
            kind: LumenKind::Int,
            as_: LumenValueData { integer: *i },
        },
        ScriptValue::F64(f) => LumenValue {
            kind: LumenKind::Float,
            as_: LumenValueData { float_: *f },
        },
        ScriptValue::Bool(b) => LumenValue {
            kind: LumenKind::Bool,
            as_: LumenValueData {
                boolean: *b as c_int,
            },
        },
        ScriptValue::Str(s) => {
            let cs = CString::new(s.as_str()).unwrap_or_default();
            let ptr = cs.as_ptr();
            keep.push(cs);
            LumenValue {
                kind: LumenKind::String,
                as_: LumenValueData { string: ptr },
            }
        }
        ScriptValue::Unit | ScriptValue::Array(_) | ScriptValue::Map(_) => LumenValue {
            kind: LumenKind::Nil,
            as_: LumenValueData { integer: 0 },
        },
    }
}

/// Copy a `LumenValue` produced by C into an owned [`ScriptValue`] the script
/// host translates into its own value type. Arrays and maps recurse; nothing
/// on the Rust side keeps a pointer into the C-side buffer after this returns.
fn lumen_to_script_value(v: &LumenValue) -> ScriptValue {
    match v.kind {
        LumenKind::Nil => ScriptValue::Unit,
        LumenKind::Bool => ScriptValue::Bool(unsafe { v.as_.boolean } != 0),
        LumenKind::Int => ScriptValue::I64(unsafe { v.as_.integer }),
        LumenKind::Float => ScriptValue::F64(unsafe { v.as_.float_ }),
        LumenKind::String => {
            let p = unsafe { v.as_.string };
            if p.is_null() {
                ScriptValue::Str(String::new())
            } else {
                ScriptValue::Str(unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned())
            }
        }
        LumenKind::Array => {
            let view = unsafe { v.as_.array };
            let items: &[LumenValue] = if view.items.is_null() || view.len == 0 {
                &[]
            } else {
                unsafe { std::slice::from_raw_parts(view.items, view.len) }
            };
            ScriptValue::Array(items.iter().map(lumen_to_script_value).collect())
        }
        LumenKind::Map => {
            let view = unsafe { v.as_.map };
            let entries: &[LumenMapEntry] = if view.entries.is_null() || view.len == 0 {
                &[]
            } else {
                unsafe { std::slice::from_raw_parts(view.entries, view.len) }
            };
            let mut m = HashMap::with_capacity(entries.len());
            for e in entries {
                let key = if e.key.is_null() {
                    String::new()
                } else {
                    unsafe { CStr::from_ptr(e.key) }
                        .to_string_lossy()
                        .into_owned()
                };
                m.insert(key, lumen_to_script_value(&e.value));
            }
            ScriptValue::Map(m)
        }
    }
}

// ============================================================
// Array read-back cache.
//
// A process-wide copy of every array signal, so `lumen_signal_get_array`
// answers from any thread, before or during a run. The embedder's writes
// land in it at once; the running app copies the arrays it changed (a
// script's write, a `<for>` an edit changed) into it at the end of every
// tick, from the system `build_run_options` installs.
// ============================================================

/// One record-shaped array-signal row: field name -> stringified value.
type ArrayRow = HashMap<String, String>;
/// Every array signal, as last written by the embedder or the app.
type ArraySignalMap = HashMap<String, Vec<ArrayRow>>;

static ARRAY_SIGNALS: OnceLock<Mutex<ArraySignalMap>> = OnceLock::new();

fn array_signals() -> &'static Mutex<ArraySignalMap> {
    ARRAY_SIGNALS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Copy `value` (UTF-8) into the caller buffer following the shared
/// string-out convention: on success writes the bytes plus a trailing
/// NUL and sets `*out_len` (when non-null) to the byte length excluding
/// the NUL. When the buffer is null or too small, sets `*out_len` to the
/// required capacity (byte length + 1 for the NUL) and returns
/// [`LumenStatus::ErrBufferTooSmall`] without touching `buf`.
fn write_string_out(
    value: &str,
    buf: *mut c_char,
    buf_len: usize,
    out_len: *mut usize,
) -> LumenStatus {
    let bytes = value.as_bytes();
    let needed = bytes.len() + 1; // include NUL
    if buf.is_null() || buf_len < needed {
        if !out_len.is_null() {
            unsafe { *out_len = needed };
        }
        return LumenStatus::ErrBufferTooSmall;
    }
    unsafe {
        ptr::copy_nonoverlapping(bytes.as_ptr(), buf as *mut u8, bytes.len());
        *buf.add(bytes.len()) = 0;
    }
    if !out_len.is_null() {
        unsafe { *out_len = bytes.len() };
    }
    LumenStatus::Ok
}

// ============================================================
// File-based-pages navigation (ABI 0.6).
//
// Navigation is a command on the shared bus, not a per-language builtin:
// these exports write the reserved `route.request` cell through the same
// `lumen_core::nav` surface the scripts' `page()` builtin and the Rust SDK use,
// so every embedding (C/C++, Python ctypes, C# P/Invoke, plugins) reaches
// the ONE resolver. Thread-safe; callable before or during a run. The
// runtime resolves the target by longest existing `.lmn` prefix.
// ============================================================

/// `history.back`: step one entry back in the in-memory history stack
/// (desktop). No-op at the start of history. Thread-safe.
#[unsafe(no_mangle)]
pub extern "C" fn lumen_history_back() -> LumenStatus {
    catch(|| {
        lumen_core::nav::back();
        LumenStatus::Ok
    })
}

/// `history.forward`: step one entry forward in the in-memory history stack
/// (desktop). No-op at the end of history. Thread-safe.
#[unsafe(no_mangle)]
pub extern "C" fn lumen_history_forward() -> LumenStatus {
    catch(|| {
        lumen_core::nav::forward();
        LumenStatus::Ok
    })
}

/// `window.location_path`: read the current page path into `buf` (UTF-8 +
/// trailing NUL),
/// following the shared string-out convention: on success `*out_len` (when
/// non-null) is the byte length excluding the NUL; when `buf` is null or too
/// small, `*out_len` is set to the required capacity and
/// [`LumenStatus::ErrBufferTooSmall`] is returned. Empty before the first
/// page mounts. Thread-safe (reads the `lumen_core::nav` current-page mirror,
/// which lags a resolved navigation by at most one tick).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_window_location_path(
    buf: *mut c_char,
    buf_len: usize,
    out_len: *mut usize,
) -> LumenStatus {
    catch(|| write_string_out(&lumen_core::nav::current(), buf, buf_len, out_len))
}

/// Replace the contents of an array signal. `value` must be a
/// `LUMEN_ARRAY` of `LUMEN_MAP` entries - each map becomes one row
/// (string->string after stringification) consumed by `<for>` markup.
/// Pointer is borrowed for the duration of the call; Lumen copies
/// immediately. Embedder may free buffers as soon as this returns.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_signal_set_array(
    name: *const c_char,
    value: *const LumenValue,
) -> LumenStatus {
    catch(|| {
        if name.is_null() || value.is_null() {
            return LumenStatus::ErrBadArg;
        }
        let n = match unsafe { CStr::from_ptr(name) }.to_str() {
            Ok(s) => s.to_owned(),
            Err(_) => return LumenStatus::ErrBadArg,
        };
        let v = unsafe { &*value };
        if v.kind != LumenKind::Array {
            set_last_error("lumen_signal_set_array: value.kind must be LUMEN_ARRAY");
            return LumenStatus::ErrInvalidValue;
        }
        let arr = unsafe { v.as_.array };
        let items_slice: &[LumenValue] = if arr.items.is_null() || arr.len == 0 {
            &[]
        } else {
            unsafe { std::slice::from_raw_parts(arr.items, arr.len) }
        };
        let mut rows: Vec<HashMap<String, String>> = Vec::with_capacity(items_slice.len());
        for row in items_slice {
            let mut map: HashMap<String, String> = HashMap::new();
            if row.kind == LumenKind::Map {
                let mv = unsafe { row.as_.map };
                let entries: &[LumenMapEntry] = if mv.entries.is_null() || mv.len == 0 {
                    &[]
                } else {
                    unsafe { std::slice::from_raw_parts(mv.entries, mv.len) }
                };
                for e in entries {
                    let k = if e.key.is_null() {
                        String::new()
                    } else {
                        unsafe { CStr::from_ptr(e.key) }
                            .to_string_lossy()
                            .into_owned()
                    };
                    map.insert(k, stringify_lumen(&e.value));
                }
            }
            rows.push(map);
        }
        array_signals()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(n.clone(), rows.clone());
        push_external_array(n, rows);
        LumenStatus::Ok
    })
}

/// Clear a signal (scalar => empty string, array => empty vec).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_signal_clear(name: *const c_char) -> LumenStatus {
    catch(|| {
        if name.is_null() {
            return LumenStatus::ErrBadArg;
        }
        let n = match unsafe { CStr::from_ptr(name) }.to_str() {
            Ok(s) => s,
            Err(_) => return LumenStatus::ErrBadArg,
        };
        array_signals()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(n.to_owned(), Vec::new());
        push_external_clear(n);
        LumenStatus::Ok
    })
}

/// Read an array signal into `*out` (ABI 0.21): a `LUMEN_ARRAY` with one
/// `LUMEN_MAP` per row, each field a `LUMEN_STRING`, in the shape
/// [`lumen_signal_set_array`] takes. It holds what was written last, by the
/// embedder or by the running app (a script, a two-way binding), as of the
/// last finished tick. The caller owns the value and releases it with
/// [`lumen_value_free`]. Fields come in name order.
///
/// Returns [`LumenStatus::ErrBadArg`] when `name` is null / non-UTF-8, `out`
/// is null, or no array signal by that name exists.
///
/// # Safety
///
/// `name` must be null or NUL-terminated; `out` must be null or point to
/// writable storage for one [`LumenValue`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_signal_get_array(
    name: *const c_char,
    out: *mut LumenValue,
) -> LumenStatus {
    catch(|| {
        let Some(n) = typed_signal_name(name) else {
            set_last_error("lumen_signal_get_array: null or non-utf8 name");
            return LumenStatus::ErrBadArg;
        };
        if out.is_null() {
            set_last_error("lumen_signal_get_array: null out");
            return LumenStatus::ErrBadArg;
        }
        let rows = array_signals()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&n)
            .cloned();
        let Some(rows) = rows else {
            set_last_error(format!("lumen_signal_get_array: no array signal {n:?}"));
            return LumenStatus::ErrBadArg;
        };
        // SAFETY: checked non-null; the caller hands writable storage.
        unsafe { out.write(owned_lumen_value(&rows_to_script(rows))) };
        LumenStatus::Ok
    })
}

fn stringify_lumen(v: &LumenValue) -> String {
    match v.kind {
        LumenKind::Nil => String::new(),
        LumenKind::Bool => (unsafe { v.as_.boolean } != 0).to_string(),
        LumenKind::Int => unsafe { v.as_.integer }.to_string(),
        LumenKind::Float => format!("{}", unsafe { v.as_.float_ }),
        LumenKind::String => {
            let p = unsafe { v.as_.string };
            if p.is_null() {
                String::new()
            } else {
                unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
            }
        }
        LumenKind::Array | LumenKind::Map => String::new(),
    }
}

// ============================================================
// Typed scalar accessors - the one scalar signal family.
//
// Every scalar signal is set and read through a `set_<type>` /
// `get_<type>` pair keyed by name alone: string, int64, float64, bool,
// color. A setter pushes the typed `PropertyValue` onto the cross-thread
// property bus, which the running app drains into its `PropertyStore`
// on the next tick; the core records the write in its cross-thread mirror
// of that store at once. The mirror is what every getter reads: the app
// copies each changed cell into it at the end of every tick, so a getter
// sees what a script, a two-way binding or the embedder wrote last,
// before the app runs, during the run, and from any thread.
//
// Every accessor is keyed by signal name alone. Signals are global, so
// there is no app handle to pass and none of these take one.
// ============================================================

use std::sync::OnceLock;

fn typed_signal_name(name: *const c_char) -> Option<String> {
    if name.is_null() {
        return None;
    }
    let s = unsafe { CStr::from_ptr(name) }.to_str().ok()?;
    Some(s.to_owned())
}

/// Build a `PropertyKey::Global` for a signal name.
fn global_key(name: &str) -> PropertyKey {
    PropertyKey::Global(Arc::<str>::from(name))
}

/// Write one typed scalar onto the bus the app drains; the core records it
/// in the cross-thread mirror the getters read at once.
fn write_typed(name: &str, value: PropertyValue) {
    push_external_property(global_key(name), value);
}

/// The committed value of the global signal `name`, as the cross-thread
/// mirror holds it.
fn typed_read(name: &str) -> Option<PropertyValue> {
    typed_property(&global_key(name))
}

/// Set a scalar signal to a UTF-8 string. A null `value` writes an empty
/// string. Thread-safe.
///
/// `bind-text="..."` markup observes the new string on the next tick, and
/// [`lumen_signal_get_str`] reads it back at once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_signal_set_str(
    name: *const c_char,
    value: *const c_char,
) -> LumenStatus {
    catch(|| {
        let Some(n) = typed_signal_name(name) else {
            set_last_error("lumen_signal_set_str: null or non-utf8 name");
            return LumenStatus::ErrBadArg;
        };
        let v: Arc<str> = if value.is_null() {
            Arc::<str>::from("")
        } else {
            match unsafe { CStr::from_ptr(value) }.to_str() {
                Ok(s) => Arc::<str>::from(s),
                Err(_) => {
                    set_last_error("lumen_signal_set_str: value is not utf-8");
                    return LumenStatus::ErrBadArg;
                }
            }
        };
        write_typed(&n, PropertyValue::Str(v));
        LumenStatus::Ok
    })
}

/// Read a scalar signal as a UTF-8 string into a caller-provided buffer.
///
/// On success copies the value plus a trailing NUL into `buf` and, when
/// `out_len` is non-null, sets `*out_len` to the byte length (excluding
/// the NUL). When `buf` is null or `buf_len` is too small, sets
/// `*out_len` to the required capacity (byte length + 1) and returns
/// [`LumenStatus::ErrBufferTooSmall`] without writing `buf`; call once
/// with a null/zero buffer to size it, then again to fill.
///
/// Returns [`LumenStatus::ErrBadArg`] when `name` is null / non-UTF-8, or
/// when the signal holds no string. Reads what was written last, by the
/// embedder or by the running app (a script, a two-way binding), as of the
/// last finished tick; a `clear` leaves an empty string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_signal_get_str(
    name: *const c_char,
    buf: *mut c_char,
    buf_len: usize,
    out_len: *mut usize,
) -> LumenStatus {
    catch(|| {
        let Some(n) = typed_signal_name(name) else {
            set_last_error("lumen_signal_get_str: null or non-utf8 name");
            return LumenStatus::ErrBadArg;
        };
        match typed_read(&n) {
            Some(PropertyValue::Str(s)) => write_string_out(&s, buf, buf_len, out_len),
            _ => {
                set_last_error("lumen_signal_get_str: no string signal by that name");
                LumenStatus::ErrBadArg
            }
        }
    })
}

/// Set a scalar signal to a 64-bit signed integer, typed.
///
/// The cell keeps the integer (no stringify-on-write, no parse-on-read).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_signal_set_int64(name: *const c_char, value: i64) -> LumenStatus {
    catch(|| {
        let Some(n) = typed_signal_name(name) else {
            set_last_error("lumen_signal_set_int64: null or non-utf8 name");
            return LumenStatus::ErrBadArg;
        };
        write_typed(&n, PropertyValue::I64(value));
        LumenStatus::Ok
    })
}

/// Read a scalar signal as a 64-bit signed integer, typed. Returns
/// [`LumenStatus::ErrBadArg`] when the signal holds no number. Reads what
/// was written last, as [`lumen_signal_get_str`] does.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_signal_get_int64(name: *const c_char, out: *mut i64) -> LumenStatus {
    catch(|| {
        let Some(n) = typed_signal_name(name) else {
            set_last_error("lumen_signal_get_int64: null or non-utf8 name");
            return LumenStatus::ErrBadArg;
        };
        if out.is_null() {
            set_last_error("lumen_signal_get_int64: null out pointer");
            return LumenStatus::ErrBadArg;
        }
        match typed_read(&n) {
            Some(PropertyValue::I64(v)) => {
                unsafe { *out = v };
                LumenStatus::Ok
            }
            Some(PropertyValue::F64(v)) => {
                unsafe { *out = v as i64 };
                LumenStatus::Ok
            }
            Some(PropertyValue::Bool(b)) => {
                unsafe { *out = b as i64 };
                LumenStatus::Ok
            }
            _ => LumenStatus::ErrBadArg,
        }
    })
}

/// Set a scalar signal to an IEEE-754 double, typed.
///
/// The cell keeps the double.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_signal_set_float64(name: *const c_char, value: f64) -> LumenStatus {
    catch(|| {
        let Some(n) = typed_signal_name(name) else {
            set_last_error("lumen_signal_set_float64: null or non-utf8 name");
            return LumenStatus::ErrBadArg;
        };
        write_typed(&n, PropertyValue::F64(value));
        LumenStatus::Ok
    })
}

/// Read a scalar signal as an IEEE-754 double, typed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_signal_get_float64(
    name: *const c_char,
    out: *mut f64,
) -> LumenStatus {
    catch(|| {
        let Some(n) = typed_signal_name(name) else {
            set_last_error("lumen_signal_get_float64: null or non-utf8 name");
            return LumenStatus::ErrBadArg;
        };
        if out.is_null() {
            set_last_error("lumen_signal_get_float64: null out pointer");
            return LumenStatus::ErrBadArg;
        }
        match typed_read(&n) {
            Some(PropertyValue::F64(v)) => {
                unsafe { *out = v };
                LumenStatus::Ok
            }
            Some(PropertyValue::I64(v)) => {
                unsafe { *out = v as f64 };
                LumenStatus::Ok
            }
            _ => LumenStatus::ErrBadArg,
        }
    })
}

/// Set a scalar signal to a boolean, typed.
///
/// The cell keeps the boolean.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_signal_set_bool(name: *const c_char, value: bool) -> LumenStatus {
    catch(|| {
        let Some(n) = typed_signal_name(name) else {
            set_last_error("lumen_signal_set_bool: null or non-utf8 name");
            return LumenStatus::ErrBadArg;
        };
        write_typed(&n, PropertyValue::Bool(value));
        LumenStatus::Ok
    })
}

/// Read a scalar signal as a boolean, typed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_signal_get_bool(name: *const c_char, out: *mut bool) -> LumenStatus {
    catch(|| {
        let Some(n) = typed_signal_name(name) else {
            set_last_error("lumen_signal_get_bool: null or non-utf8 name");
            return LumenStatus::ErrBadArg;
        };
        if out.is_null() {
            set_last_error("lumen_signal_get_bool: null out pointer");
            return LumenStatus::ErrBadArg;
        }
        match typed_read(&n) {
            Some(PropertyValue::Bool(b)) => {
                unsafe { *out = b };
                LumenStatus::Ok
            }
            Some(PropertyValue::I64(v)) => {
                unsafe { *out = v != 0 };
                LumenStatus::Ok
            }
            _ => LumenStatus::ErrBadArg,
        }
    })
}

/// Set a scalar signal to a 4-byte RGBA color (each channel in 0..=255).
/// `rgba` must point to at least 4 bytes (`R`, `G`, `B`, `A`).
///
/// Pushes `PropertyValue::Color` (channels normalised to `[0, 1]`
/// floats) through the typed-property bus.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_signal_set_color(
    name: *const c_char,
    rgba: *const u8,
) -> LumenStatus {
    catch(|| {
        let Some(n) = typed_signal_name(name) else {
            set_last_error("lumen_signal_set_color: null or non-utf8 name");
            return LumenStatus::ErrBadArg;
        };
        if rgba.is_null() {
            set_last_error("lumen_signal_set_color: null rgba pointer");
            return LumenStatus::ErrBadArg;
        }
        let bytes = unsafe { std::slice::from_raw_parts(rgba, 4) };
        let arr = [bytes[0], bytes[1], bytes[2], bytes[3]];
        let color = Color::rgba(
            (arr[0] as f32) / 255.0,
            (arr[1] as f32) / 255.0,
            (arr[2] as f32) / 255.0,
            (arr[3] as f32) / 255.0,
        );
        write_typed(&n, PropertyValue::Color(color));
        LumenStatus::Ok
    })
}

/// Read a scalar signal as a 4-byte RGBA color. `out` must point to at
/// least 4 writable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_signal_get_color(name: *const c_char, out: *mut u8) -> LumenStatus {
    catch(|| {
        let Some(n) = typed_signal_name(name) else {
            set_last_error("lumen_signal_get_color: null or non-utf8 name");
            return LumenStatus::ErrBadArg;
        };
        if out.is_null() {
            set_last_error("lumen_signal_get_color: null out pointer");
            return LumenStatus::ErrBadArg;
        }
        match typed_read(&n) {
            Some(PropertyValue::Color(c)) => {
                let dst = unsafe { std::slice::from_raw_parts_mut(out, 4) };
                dst.copy_from_slice(&c.to_rgba8());
                LumenStatus::Ok
            }
            _ => LumenStatus::ErrBadArg,
        }
    })
}

/// Returns a static, NUL-terminated UTF-8 description of `status`. Useful for
/// log messages on a non-OK return without an `lumen_last_error` round-trip
/// (which carries the thread-local context message instead of the status
/// enum's canonical name). The returned pointer lives for the program's
/// lifetime; callers must not free it.
#[unsafe(no_mangle)]
pub extern "C" fn lumen_status_message(status: LumenStatus) -> *const c_char {
    let s: &'static [u8] = match status {
        LumenStatus::Ok => b"ok\0",
        LumenStatus::ErrBadPath => b"bad path argument\0",
        LumenStatus::ErrBadArg => b"bad argument\0",
        LumenStatus::ErrRuntime => b"runtime error\0",
        LumenStatus::ErrInternal => b"internal error\0",
        LumenStatus::ErrParse => b"parse error\0",
        LumenStatus::ErrCss => b"css error\0",
        LumenStatus::ErrAsset => b"asset error\0",
        LumenStatus::ErrWindow => b"window backend error\0",
        LumenStatus::ErrScript => b"script error\0",
        LumenStatus::ErrIo => b"io error\0",
        LumenStatus::ErrInvalidHandle => b"invalid handle\0",
        LumenStatus::ErrInvalidValue => b"invalid value\0",
        LumenStatus::ErrPanic => b"rust panic across ffi\0",
        LumenStatus::ErrBufferTooSmall => b"output buffer too small\0",
    };
    s.as_ptr() as *const c_char
}

// ============================================================
// Dynamic DOM read side (ABI 0.8): query / get_by_id / traversal
//
// A `LumenNode` is a packed handle (`0` = no node). All calls read the
// process-shared per-tick DOM snapshot the runtime publishes each frame,
// so they take no `LumenApp` handle (matching `lumen_window_set_href`). Selector
// grammar is the CSS Selectors-4 subset the cascade matcher accepts.
// ============================================================

/// Opaque packed node handle. `0` means "no node".
pub type LumenNode = u64;

/// Owned list of node handles returned by a query / children call. Free
/// with [`lumen_nodelist_free`]; index with [`lumen_nodelist_get`].
#[repr(C)]
pub struct LumenNodeList {
    /// Heap pointer to `len` contiguous [`LumenNode`] handles, or null
    /// when `len == 0`.
    pub ptr: *mut LumenNode,
    /// Number of handles.
    pub len: usize,
}

fn empty_node_list() -> LumenNodeList {
    LumenNodeList {
        ptr: ptr::null_mut(),
        len: 0,
    }
}

fn node_list_from(nodes: Vec<u64>) -> LumenNodeList {
    if nodes.is_empty() {
        return empty_node_list();
    }
    let mut boxed = nodes.into_boxed_slice();
    let list = LumenNodeList {
        ptr: boxed.as_mut_ptr(),
        len: boxed.len(),
    };
    std::mem::forget(boxed);
    list
}

fn ffi_selector(selector: *const c_char, ctx: &str) -> Result<String, LumenStatus> {
    if selector.is_null() {
        set_last_error(format!("{ctx}: null selector"));
        return Err(LumenStatus::ErrBadArg);
    }
    match unsafe { CStr::from_ptr(selector) }.to_str() {
        Ok(s) => Ok(s.to_owned()),
        Err(_) => {
            set_last_error(format!("{ctx}: selector not utf-8"));
            Err(LumenStatus::ErrBadArg)
        }
    }
}

/// Run a CSS selector against the current DOM snapshot of the app the
/// calling thread ticks (inside a callback, the app that fired it; on any
/// other thread, the process's only app), writing the matches (document
/// order) into `*out_list`. On success the caller owns
/// the list and must release it with [`lumen_nodelist_free`]. A bad
/// selector returns [`LumenStatus::ErrCss`]. Thread-safe.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_query(
    selector: *const c_char,
    out_list: *mut LumenNodeList,
) -> LumenStatus {
    catch(|| {
        if out_list.is_null() {
            set_last_error("lumen_query: null out_list");
            return LumenStatus::ErrBadArg;
        }
        let sel = match ffi_selector(selector, "lumen_query") {
            Ok(s) => s,
            Err(status) => return status,
        };
        match lumen_script::node_query::run_query(&sel) {
            Ok(q) => {
                unsafe { *out_list = node_list_from(q.nodes) };
                LumenStatus::Ok
            }
            Err(e) => {
                set_last_error(format!("lumen_query: {e}"));
                LumenStatus::ErrCss
            }
        }
    })
}

/// Number of matches for `selector`, written to `*out_len`. Thread-safe.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_query_len(
    selector: *const c_char,
    out_len: *mut usize,
) -> LumenStatus {
    catch(|| {
        if out_len.is_null() {
            set_last_error("lumen_query_len: null out_len");
            return LumenStatus::ErrBadArg;
        }
        let sel = match ffi_selector(selector, "lumen_query_len") {
            Ok(s) => s,
            Err(status) => return status,
        };
        match lumen_script::node_query::run_query(&sel) {
            Ok(q) => {
                unsafe { *out_len = q.len() };
                LumenStatus::Ok
            }
            Err(e) => {
                set_last_error(format!("lumen_query_len: {e}"));
                LumenStatus::ErrCss
            }
        }
    })
}

/// Bevy `single()` contract: succeed only when `selector` matches exactly
/// one node, writing it to `*out`. Zero or many matches returns
/// [`LumenStatus::ErrBadArg`] (and sets `*out` to `0`). Thread-safe.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_query_single(
    selector: *const c_char,
    out: *mut LumenNode,
) -> LumenStatus {
    catch(|| {
        if out.is_null() {
            set_last_error("lumen_query_single: null out");
            return LumenStatus::ErrBadArg;
        }
        unsafe { *out = 0 };
        let sel = match ffi_selector(selector, "lumen_query_single") {
            Ok(s) => s,
            Err(status) => return status,
        };
        match lumen_script::node_query::run_query(&sel) {
            Ok(q) => match q.single() {
                Ok(node) => {
                    unsafe { *out = node };
                    LumenStatus::Ok
                }
                Err(msg) => {
                    set_last_error(format!("lumen_query_single: {msg}"));
                    LumenStatus::ErrBadArg
                }
            },
            Err(e) => {
                set_last_error(format!("lumen_query_single: {e}"));
                LumenStatus::ErrCss
            }
        }
    })
}

/// Fast id lookup. Writes the matching node to `*out`, or `0` when no
/// element carries `id`. Thread-safe.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_get_by_id(id: *const c_char, out: *mut LumenNode) -> LumenStatus {
    catch(|| {
        if out.is_null() {
            set_last_error("lumen_get_by_id: null out");
            return LumenStatus::ErrBadArg;
        }
        let id = match ffi_selector(id, "lumen_get_by_id") {
            Ok(s) => s,
            Err(status) => return status,
        };
        unsafe { *out = lumen_script::node_query::run_get_by_id(&id).unwrap_or(0) };
        LumenStatus::Ok
    })
}

/// Write the document root node to `*out` (`0` before the first tick).
/// Thread-safe.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_document(out: *mut LumenNode) -> LumenStatus {
    catch(|| {
        if out.is_null() {
            set_last_error("lumen_document: null out");
            return LumenStatus::ErrBadArg;
        }
        unsafe { *out = lumen_script::node_query::run_document().unwrap_or(0) };
        LumenStatus::Ok
    })
}

/// Shared body for the single-handle traversal getters: resolve `node`,
/// apply `f`, write the result (`0` when absent) to `*out`.
fn node_relation(
    node: LumenNode,
    out: *mut LumenNode,
    ctx: &str,
    f: impl FnOnce(u64) -> Option<u64>,
) -> LumenStatus {
    if out.is_null() {
        set_last_error(format!("{ctx}: null out"));
        return LumenStatus::ErrBadArg;
    }
    unsafe { *out = f(node).unwrap_or(0) };
    LumenStatus::Ok
}

/// Parent of `node` (`0` for a root or unknown handle). Thread-safe.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_node_parent(node: LumenNode, out: *mut LumenNode) -> LumenStatus {
    catch(|| {
        node_relation(
            node,
            out,
            "lumen_node_parent",
            lumen_script::node_query::node_parent,
        )
    })
}

/// First child of `node` (`0` when none). Thread-safe.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_node_first_child(
    node: LumenNode,
    out: *mut LumenNode,
) -> LumenStatus {
    catch(|| {
        node_relation(
            node,
            out,
            "lumen_node_first_child",
            lumen_script::node_query::node_first_child,
        )
    })
}

/// Last child of `node` (`0` when none). Thread-safe.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_node_last_child(
    node: LumenNode,
    out: *mut LumenNode,
) -> LumenStatus {
    catch(|| {
        node_relation(
            node,
            out,
            "lumen_node_last_child",
            lumen_script::node_query::node_last_child,
        )
    })
}

/// Next sibling of `node` (`0` when none). Thread-safe.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_node_next(node: LumenNode, out: *mut LumenNode) -> LumenStatus {
    catch(|| {
        node_relation(
            node,
            out,
            "lumen_node_next",
            lumen_script::node_query::node_next,
        )
    })
}

/// Previous sibling of `node` (`0` when none). Thread-safe.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_node_prev(node: LumenNode, out: *mut LumenNode) -> LumenStatus {
    catch(|| {
        node_relation(
            node,
            out,
            "lumen_node_prev",
            lumen_script::node_query::node_prev,
        )
    })
}

/// Children of `node` in document order, written to `*out_list` (own +
/// free with [`lumen_nodelist_free`]). Thread-safe.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_node_children(
    node: LumenNode,
    out_list: *mut LumenNodeList,
) -> LumenStatus {
    catch(|| {
        if out_list.is_null() {
            set_last_error("lumen_node_children: null out_list");
            return LumenStatus::ErrBadArg;
        }
        unsafe { *out_list = node_list_from(lumen_script::node_query::node_children(node)) };
        LumenStatus::Ok
    })
}

/// Nearest ancestor-or-self of `node` matching `selector`, written to
/// `*out` (`0` when none). Bad selector returns [`LumenStatus::ErrCss`].
/// Thread-safe.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_node_closest(
    node: LumenNode,
    selector: *const c_char,
    out: *mut LumenNode,
) -> LumenStatus {
    catch(|| {
        if out.is_null() {
            set_last_error("lumen_node_closest: null out");
            return LumenStatus::ErrBadArg;
        }
        unsafe { *out = 0 };
        let sel = match ffi_selector(selector, "lumen_node_closest") {
            Ok(s) => s,
            Err(status) => return status,
        };
        match lumen_script::node_query::node_closest(node, &sel) {
            Ok(hit) => {
                unsafe { *out = hit.unwrap_or(0) };
                LumenStatus::Ok
            }
            Err(e) => {
                set_last_error(format!("lumen_node_closest: {e}"));
                LumenStatus::ErrCss
            }
        }
    })
}

/// Whether `node` is present in the current snapshot (`1`) or not (`0`),
/// written to `*out`. The snapshot rebuilds each tick, so a despawned node
/// reads `0`. Thread-safe.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_node_valid(node: LumenNode, out: *mut c_int) -> LumenStatus {
    catch(|| {
        if out.is_null() {
            set_last_error("lumen_node_valid: null out");
            return LumenStatus::ErrBadArg;
        }
        unsafe { *out = lumen_script::node_query::node_valid(node) as c_int };
        LumenStatus::Ok
    })
}

/// Read the handle at `index` in `list`, written to `*out`. Out-of-range
/// (or null list) returns [`LumenStatus::ErrBadArg`]. The iteration
/// primitive: walk `0..list.len`. Thread-safe.
///
/// # Safety
/// `list` must be a list returned by a query / children call and not yet
/// freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_nodelist_get(
    list: LumenNodeList,
    index: usize,
    out: *mut LumenNode,
) -> LumenStatus {
    catch(|| {
        if out.is_null() {
            set_last_error("lumen_nodelist_get: null out");
            return LumenStatus::ErrBadArg;
        }
        if list.ptr.is_null() || index >= list.len {
            set_last_error("lumen_nodelist_get: index out of range");
            return LumenStatus::ErrBadArg;
        }
        unsafe { *out = *list.ptr.add(index) };
        LumenStatus::Ok
    })
}

/// Release a [`LumenNodeList`] returned by a query / children call.
/// Double-free / freeing a non-Lumen list is undefined; call once.
///
/// # Safety
/// `list` must come from a Lumen query / children call and not have been
/// freed already.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_nodelist_free(list: LumenNodeList) {
    if list.ptr.is_null() || list.len == 0 {
        return;
    }
    unsafe {
        drop(Box::from_raw(std::ptr::slice_from_raw_parts_mut(
            list.ptr, list.len,
        )));
    }
}

// ============================================================
// Low-level introspection (phase 5), over the C-ABI. Read-only over the
// per-tick snapshot; no `LumenApp` handle. `computed_style` / `attrs` /
// `component` / `signals_all` return owned key-value buffers freed with
// `lumen_kvlist_free`; `classes` / `components` return an owned string
// buffer freed with `lumen_strlist_free`; `dump_tree` / `outer_markup`
// return an owned C string freed with `lumen_string_free`.
// ============================================================

/// Post-layout box (design 4.7 `rect()` / `content_rect()`). Local `x` / `y`
/// are relative to the parent; `client_*` are window coordinates.
#[repr(C)]
pub struct LumenRect {
    /// Local x.
    pub x: f64,
    /// Local y.
    pub y: f64,
    /// Width.
    pub width: f64,
    /// Height.
    pub height: f64,
    /// Window-space x.
    pub client_x: f64,
    /// Window-space y.
    pub client_y: f64,
}

/// Scroll offsets + travel limits (`scroll()`).
#[repr(C)]
pub struct LumenScroll {
    /// Horizontal offset.
    pub x: f64,
    /// Vertical offset.
    pub y: f64,
    /// Max horizontal offset.
    pub max_x: f64,
    /// Max vertical offset.
    pub max_y: f64,
}

/// Pointer state snapshot (`pointer_state()`).
#[repr(C)]
pub struct LumenPointerState {
    /// Window-space x.
    pub x: f64,
    /// Window-space y.
    pub y: f64,
    /// Non-zero while the pointer is inside the window.
    pub inside: c_int,
    /// Bit 0 set while the primary button is held.
    pub buttons: u32,
    /// Shift held.
    pub shift: c_int,
    /// Control held.
    pub ctrl: c_int,
    /// Alt held.
    pub alt: c_int,
    /// Super / Command held.
    pub super_: c_int,
}

/// Per-frame counters (`frame_info()`).
#[repr(C)]
pub struct LumenFrameInfo {
    /// Monotonic tick counter.
    pub frame: u64,
    /// Milliseconds since the previous frame.
    pub dt_ms: f64,
    /// Layout-dirty element count.
    pub dirty_count: u64,
}

/// One `(key, value)` pair in a [`LumenKVList`]. Both are owned, UTF-8,
/// NUL-terminated strings freed by [`lumen_kvlist_free`].
#[repr(C)]
pub struct LumenKV {
    /// Owned key.
    pub key: *mut c_char,
    /// Owned value.
    pub value: *mut c_char,
}

/// Owned key-value buffer returned by the string-map introspection reads.
/// Free with [`lumen_kvlist_free`].
#[repr(C)]
pub struct LumenKVList {
    /// Heap pointer to `len` pairs, or null when `len == 0`.
    pub ptr: *mut LumenKV,
    /// Number of pairs.
    pub len: usize,
}

/// Owned string buffer returned by `classes` / `components`. Free with
/// [`lumen_strlist_free`].
#[repr(C)]
pub struct LumenStrList {
    /// Heap pointer to `len` owned C strings, or null when `len == 0`.
    pub ptr: *mut *mut c_char,
    /// Number of strings.
    pub len: usize,
}

fn owned_cstring(s: &str) -> *mut c_char {
    CString::new(s).unwrap_or_default().into_raw()
}

fn kvlist_from(pairs: Vec<(String, String)>) -> LumenKVList {
    if pairs.is_empty() {
        return LumenKVList {
            ptr: ptr::null_mut(),
            len: 0,
        };
    }
    let mut boxed: Box<[LumenKV]> = pairs
        .into_iter()
        .map(|(k, v)| LumenKV {
            key: owned_cstring(&k),
            value: owned_cstring(&v),
        })
        .collect();
    let list = LumenKVList {
        ptr: boxed.as_mut_ptr(),
        len: boxed.len(),
    };
    std::mem::forget(boxed);
    list
}

fn strlist_from(items: Vec<String>) -> LumenStrList {
    if items.is_empty() {
        return LumenStrList {
            ptr: ptr::null_mut(),
            len: 0,
        };
    }
    let mut boxed: Box<[*mut c_char]> = items.iter().map(|s| owned_cstring(s)).collect();
    let list = LumenStrList {
        ptr: boxed.as_mut_ptr(),
        len: boxed.len(),
    };
    std::mem::forget(boxed);
    list
}

fn rect_to_ffi(r: lumen_script::introspect::NodeRect) -> LumenRect {
    LumenRect {
        x: r.x as f64,
        y: r.y as f64,
        width: r.width as f64,
        height: r.height as f64,
        client_x: r.client_x as f64,
        client_y: r.client_y as f64,
    }
}

/// Post-layout border-box of `node`, written to `*out`. Thread-safe.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_node_rect(node: LumenNode, out: *mut LumenRect) -> LumenStatus {
    catch(|| {
        if out.is_null() {
            set_last_error("lumen_node_rect: null out");
            return LumenStatus::ErrBadArg;
        }
        match lumen_script::introspect::node_rect(node) {
            Some(r) => {
                unsafe { *out = rect_to_ffi(r) };
                LumenStatus::Ok
            }
            None => LumenStatus::ErrInvalidHandle,
        }
    })
}

/// Content-box (inner box minus padding + border) of `node`. Thread-safe.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_node_content_rect(
    node: LumenNode,
    out: *mut LumenRect,
) -> LumenStatus {
    catch(|| {
        if out.is_null() {
            set_last_error("lumen_node_content_rect: null out");
            return LumenStatus::ErrBadArg;
        }
        match lumen_script::introspect::node_content_rect(node) {
            Some(r) => {
                unsafe { *out = rect_to_ffi(r) };
                LumenStatus::Ok
            }
            None => LumenStatus::ErrInvalidHandle,
        }
    })
}

/// Scroll offsets + limits of `node`, written to `*out`. Thread-safe.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_node_scroll(node: LumenNode, out: *mut LumenScroll) -> LumenStatus {
    catch(|| {
        if out.is_null() {
            set_last_error("lumen_node_scroll: null out");
            return LumenStatus::ErrBadArg;
        }
        match lumen_script::introspect::node_scroll(node) {
            Some(s) => {
                unsafe {
                    *out = LumenScroll {
                        x: s.x as f64,
                        y: s.y as f64,
                        max_x: s.max_x as f64,
                        max_y: s.max_y as f64,
                    }
                };
                LumenStatus::Ok
            }
            None => LumenStatus::ErrInvalidHandle,
        }
    })
}

/// Effective visibility of `node` (`1` / `0`), written to `*out`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_node_is_visible(node: LumenNode, out: *mut c_int) -> LumenStatus {
    catch(|| {
        if out.is_null() {
            set_last_error("lumen_node_is_visible: null out");
            return LumenStatus::ErrBadArg;
        }
        unsafe { *out = c_int::from(lumen_script::introspect::node_is_visible(node)) };
        LumenStatus::Ok
    })
}

/// Resolved stacking order of `node`, written to `*out`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_node_z_index(node: LumenNode, out: *mut c_int) -> LumenStatus {
    catch(|| {
        if out.is_null() {
            set_last_error("lumen_node_z_index: null out");
            return LumenStatus::ErrBadArg;
        }
        unsafe { *out = lumen_script::introspect::node_z_index(node) as c_int };
        LumenStatus::Ok
    })
}

/// Raw `(index, generation)` of `node`, written to `*out_index` / `*out_gen`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_node_entity_id(
    node: LumenNode,
    out_index: *mut u32,
    out_gen: *mut u32,
) -> LumenStatus {
    catch(|| {
        if out_index.is_null() || out_gen.is_null() {
            set_last_error("lumen_node_entity_id: null out");
            return LumenStatus::ErrBadArg;
        }
        match lumen_script::introspect::node_entity_id(node) {
            Some((index, generation)) => {
                unsafe {
                    *out_index = index;
                    *out_gen = generation;
                }
                LumenStatus::Ok
            }
            None => LumenStatus::ErrInvalidHandle,
        }
    })
}

/// Full computed style of `node` as an owned key-value buffer. Free with
/// [`lumen_kvlist_free`]. An inspection call. Thread-safe.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_node_computed_style(
    node: LumenNode,
    out: *mut LumenKVList,
) -> LumenStatus {
    catch(|| {
        if out.is_null() {
            set_last_error("lumen_node_computed_style: null out");
            return LumenStatus::ErrBadArg;
        }
        unsafe { *out = kvlist_from(lumen_script::introspect::node_computed_style_map(node)) };
        LumenStatus::Ok
    })
}

/// Full attribute map of `node`. Free with [`lumen_kvlist_free`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_node_attrs(node: LumenNode, out: *mut LumenKVList) -> LumenStatus {
    catch(|| {
        if out.is_null() {
            set_last_error("lumen_node_attrs: null out");
            return LumenStatus::ErrBadArg;
        }
        unsafe { *out = kvlist_from(lumen_script::introspect::node_attrs(node)) };
        LumenStatus::Ok
    })
}

/// Inline-style override map of `node`. Free with [`lumen_kvlist_free`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_node_inline_style(
    node: LumenNode,
    out: *mut LumenKVList,
) -> LumenStatus {
    catch(|| {
        if out.is_null() {
            set_last_error("lumen_node_inline_style: null out");
            return LumenStatus::ErrBadArg;
        }
        unsafe { *out = kvlist_from(lumen_script::introspect::node_inline_style(node)) };
        LumenStatus::Ok
    })
}

/// Field map of `node`'s `name` component. Free with [`lumen_kvlist_free`].
/// A non-whitelisted component name returns [`LumenStatus::ErrBadArg`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_node_component(
    node: LumenNode,
    name: *const c_char,
    out: *mut LumenKVList,
) -> LumenStatus {
    catch(|| {
        if out.is_null() {
            set_last_error("lumen_node_component: null out");
            return LumenStatus::ErrBadArg;
        }
        let name = match ffi_selector(name, "lumen_node_component") {
            Ok(s) => s,
            Err(status) => return status,
        };
        match lumen_script::introspect::node_component(node, &name) {
            Ok(map) => {
                unsafe { *out = kvlist_from(map.unwrap_or_default()) };
                LumenStatus::Ok
            }
            Err(e) => {
                set_last_error(format!("lumen_node_component: {e}"));
                LumenStatus::ErrBadArg
            }
        }
    })
}

/// Class list of `node`. Free with [`lumen_strlist_free`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_node_classes(
    node: LumenNode,
    out: *mut LumenStrList,
) -> LumenStatus {
    catch(|| {
        if out.is_null() {
            set_last_error("lumen_node_classes: null out");
            return LumenStatus::ErrBadArg;
        }
        unsafe { *out = strlist_from(lumen_script::introspect::node_classes(node)) };
        LumenStatus::Ok
    })
}

/// Names of the whitelisted components present on `node`. Free with
/// [`lumen_strlist_free`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_node_components(
    node: LumenNode,
    out: *mut LumenStrList,
) -> LumenStatus {
    catch(|| {
        if out.is_null() {
            set_last_error("lumen_node_components: null out");
            return LumenStatus::ErrBadArg;
        }
        unsafe { *out = strlist_from(lumen_script::introspect::node_components(node)) };
        LumenStatus::Ok
    })
}

/// Serialize `node`'s subtree to `.lmn`-ish text. Owned C string, free with
/// [`lumen_string_free`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_node_outer_markup(
    node: LumenNode,
    out: *mut *mut c_char,
) -> LumenStatus {
    catch(|| {
        if out.is_null() {
            set_last_error("lumen_node_outer_markup: null out");
            return LumenStatus::ErrBadArg;
        }
        unsafe { *out = owned_cstring(&lumen_script::introspect::outer_markup(node)) };
        LumenStatus::Ok
    })
}

/// Serialize `node`'s children (not the node itself) to `.lmn`-ish text --
/// the read half of [`lumen_node_set_inner_markup`]. Owned C string, free
/// with [`lumen_string_free`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_node_inner_markup(
    node: LumenNode,
    out: *mut *mut c_char,
) -> LumenStatus {
    catch(|| {
        if out.is_null() {
            set_last_error("lumen_node_inner_markup: null out");
            return LumenStatus::ErrBadArg;
        }
        unsafe { *out = owned_cstring(&lumen_script::introspect::inner_markup(node)) };
        LumenStatus::Ok
    })
}

/// Whole-tree structural dump. Owned C string, free with
/// [`lumen_string_free`]. An inspection call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_dump_tree(out: *mut *mut c_char) -> LumenStatus {
    catch(|| {
        if out.is_null() {
            set_last_error("lumen_dump_tree: null out");
            return LumenStatus::ErrBadArg;
        }
        unsafe { *out = owned_cstring(&lumen_script::introspect::dump_tree()) };
        LumenStatus::Ok
    })
}

/// Current pointer state, written to `*out`. Thread-safe.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_pointer_state(out: *mut LumenPointerState) -> LumenStatus {
    catch(|| {
        if out.is_null() {
            set_last_error("lumen_pointer_state: null out");
            return LumenStatus::ErrBadArg;
        }
        let p = lumen_script::introspect::pointer_state();
        unsafe {
            *out = LumenPointerState {
                x: p.x as f64,
                y: p.y as f64,
                inside: c_int::from(p.inside),
                buttons: p.buttons,
                shift: c_int::from(p.shift),
                ctrl: c_int::from(p.ctrl),
                alt: c_int::from(p.alt),
                super_: c_int::from(p.super_),
            }
        };
        LumenStatus::Ok
    })
}

/// Current frame counters, written to `*out`. Thread-safe.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_frame_info(out: *mut LumenFrameInfo) -> LumenStatus {
    catch(|| {
        if out.is_null() {
            set_last_error("lumen_frame_info: null out");
            return LumenStatus::ErrBadArg;
        }
        let f = lumen_script::introspect::frame_info();
        unsafe {
            *out = LumenFrameInfo {
                frame: f.frame,
                dt_ms: f.dt_ms,
                dirty_count: f.dirty_count,
            }
        };
        LumenStatus::Ok
    })
}

/// The whole signal set as an owned key-value buffer. Free with
/// [`lumen_kvlist_free`]. An inspection call. Thread-safe.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_signals_all(out: *mut LumenKVList) -> LumenStatus {
    catch(|| {
        if out.is_null() {
            set_last_error("lumen_signals_all: null out");
            return LumenStatus::ErrBadArg;
        }
        unsafe { *out = kvlist_from(lumen_script::introspect::signals_all()) };
        LumenStatus::Ok
    })
}

/// Release a [`LumenKVList`] returned by an introspection read.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_kvlist_free(list: LumenKVList) {
    if list.ptr.is_null() || list.len == 0 {
        return;
    }
    unsafe {
        let slice = Box::from_raw(std::ptr::slice_from_raw_parts_mut(list.ptr, list.len));
        for kv in slice.iter() {
            if !kv.key.is_null() {
                drop(CString::from_raw(kv.key));
            }
            if !kv.value.is_null() {
                drop(CString::from_raw(kv.value));
            }
        }
    }
}

/// Release a [`LumenStrList`] returned by `classes` / `components`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_strlist_free(list: LumenStrList) {
    if list.ptr.is_null() || list.len == 0 {
        return;
    }
    unsafe {
        let slice = Box::from_raw(std::ptr::slice_from_raw_parts_mut(list.ptr, list.len));
        for s in slice.iter() {
            if !s.is_null() {
                drop(CString::from_raw(*s));
            }
        }
    }
}

/// Release an owned C string returned by `dump_tree` / `outer_markup`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_string_free(s: *mut c_char) {
    if s.is_null() {
        return;
    }
    unsafe { drop(CString::from_raw(s)) };
}

// ============================================================
// Dynamic DOM mutation (phases 2 + 3) + `window` / `document` /
// `history` (section 4.8), over the C-ABI.
//
// Mutations are fire-and-forget: each pushes a command onto the
// process-global external DOM bus, which the runtime drains into the same
// applier as script-issued mutations, so a `spawn` + chained edits from a C
// caller materialize together in one tick. Every mutator returns
// `LumenStatus` (no panic crosses the ABI); a fluent SDK wrapper returns the
// same `LumenNode` it passed in. `spawn` / `clone` write the new handle to
// an out-param.
// ============================================================

fn push_dom(cmd: lumen_script::ScriptCommand) -> LumenStatus {
    lumen_script::node_query::push_external_dom_command(cmd);
    LumenStatus::Ok
}

/// Set an attribute on `node`. KNOWN attrs (`id` / `class` / `text` /
/// `disabled`) route to their typed component; others land in the generic
/// attribute map. Thread-safe.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_node_set_attr(
    node: LumenNode,
    name: *const c_char,
    value: *const c_char,
) -> LumenStatus {
    catch(|| {
        let name = match ffi_selector(name, "lumen_node_set_attr") {
            Ok(s) => s,
            Err(status) => return status,
        };
        let value = match ffi_selector(value, "lumen_node_set_attr") {
            Ok(s) => s,
            Err(status) => return status,
        };
        push_dom(lumen_script::ScriptCommand::SetAttr { node, name, value })
    })
}

/// Remove an attribute from `node`. Thread-safe.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_node_remove_attr(
    node: LumenNode,
    name: *const c_char,
) -> LumenStatus {
    catch(|| {
        let name = match ffi_selector(name, "lumen_node_remove_attr") {
            Ok(s) => s,
            Err(status) => return status,
        };
        push_dom(lumen_script::ScriptCommand::RemoveAttr { node, name })
    })
}

/// Replace `node`'s text content. Thread-safe.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_node_set_text(node: LumenNode, text: *const c_char) -> LumenStatus {
    catch(|| {
        let text = match ffi_selector(text, "lumen_node_set_text") {
            Ok(s) => s,
            Err(status) => return status,
        };
        push_dom(lumen_script::ScriptCommand::SetNodeText { node, text })
    })
}

/// Replace `node`'s children with the subtree parsed from `markup`
/// (`element.innerHTML = ...`). Parsed by the injected front-end and spawned
/// through the same path the `<for>` reconciler uses; a no-op on the
/// precompiled-artifact path (no parser linked). Guarded: do not feed
/// untrusted content; this injects live markup. Thread-safe.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_node_set_inner_markup(
    node: LumenNode,
    markup: *const c_char,
) -> LumenStatus {
    catch(|| {
        let markup = match ffi_selector(markup, "lumen_node_set_inner_markup") {
            Ok(s) => s,
            Err(status) => return status,
        };
        push_dom(lumen_script::ScriptCommand::SetInnerMarkup { node, markup })
    })
}

/// Add one class to `node`'s class list. Thread-safe.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_node_class_add(
    node: LumenNode,
    class: *const c_char,
) -> LumenStatus {
    catch(|| {
        let class = match ffi_selector(class, "lumen_node_class_add") {
            Ok(s) => s,
            Err(status) => return status,
        };
        push_dom(lumen_script::ScriptCommand::ClassAdd { node, class })
    })
}

/// Remove one class from `node`'s class list. Thread-safe.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_node_class_remove(
    node: LumenNode,
    class: *const c_char,
) -> LumenStatus {
    catch(|| {
        let class = match ffi_selector(class, "lumen_node_class_remove") {
            Ok(s) => s,
            Err(status) => return status,
        };
        push_dom(lumen_script::ScriptCommand::ClassRemove { node, class })
    })
}

/// Toggle one class on `node`'s class list. Thread-safe.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_node_class_toggle(
    node: LumenNode,
    class: *const c_char,
) -> LumenStatus {
    catch(|| {
        let class = match ffi_selector(class, "lumen_node_class_toggle") {
            Ok(s) => s,
            Err(status) => return status,
        };
        push_dom(lumen_script::ScriptCommand::ClassToggle { node, class })
    })
}

/// Set an inline style property on `node` (`element.style`). Thread-safe.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_node_set_style(
    node: LumenNode,
    name: *const c_char,
    value: *const c_char,
) -> LumenStatus {
    catch(|| {
        let name = match ffi_selector(name, "lumen_node_set_style") {
            Ok(s) => s,
            Err(status) => return status,
        };
        let value = match ffi_selector(value, "lumen_node_set_style") {
            Ok(s) => s,
            Err(status) => return status,
        };
        push_dom(lumen_script::ScriptCommand::SetStyleProp { node, name, value })
    })
}

/// Remove an inline style property from `node`. Thread-safe.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_node_remove_style(
    node: LumenNode,
    name: *const c_char,
) -> LumenStatus {
    catch(|| {
        let name = match ffi_selector(name, "lumen_node_remove_style") {
            Ok(s) => s,
            Err(status) => return status,
        };
        push_dom(lumen_script::ScriptCommand::RemoveStyleProp { node, name })
    })
}

/// Deep-clone `source`'s subtree into a fresh detached node, writing its
/// handle to `*out`. Thread-safe.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_node_clone(source: LumenNode, out: *mut LumenNode) -> LumenStatus {
    catch(|| {
        if out.is_null() {
            set_last_error("lumen_node_clone: null out");
            return LumenStatus::ErrBadArg;
        }
        let (handle, cmd) = lumen_script::node_query::build_clone(source);
        unsafe { *out = handle };
        push_dom(cmd)
    })
}

/// Append `child` under `parent` (`appendChild`). Thread-safe.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_node_append(parent: LumenNode, child: LumenNode) -> LumenStatus {
    catch(|| {
        push_dom(lumen_script::ScriptCommand::Insert {
            parent,
            node: child,
            before: 0,
        })
    })
}

/// Insert `child` under `parent` before `reference` (`insertBefore`).
/// A `reference` of `0` appends. Thread-safe.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_node_insert_before(
    parent: LumenNode,
    child: LumenNode,
    reference: LumenNode,
) -> LumenStatus {
    catch(|| {
        push_dom(lumen_script::ScriptCommand::Insert {
            parent,
            node: child,
            before: reference,
        })
    })
}

/// Attach `node` under `parent` (`node.set_parent` / reparent). Thread-safe.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_node_set_parent(node: LumenNode, parent: LumenNode) -> LumenStatus {
    catch(|| {
        push_dom(lumen_script::ScriptCommand::Insert {
            parent,
            node,
            before: 0,
        })
    })
}

/// Replace `old` with `new` in `old`'s parent, despawning `old`'s subtree.
/// Thread-safe.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_node_replace_with(old: LumenNode, new: LumenNode) -> LumenStatus {
    catch(|| push_dom(lumen_script::ScriptCommand::ReplaceWith { old, new }))
}

/// Detach and despawn `node` and its subtree (`node.remove`). Thread-safe.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_node_remove(node: LumenNode) -> LumenStatus {
    catch(|| push_dom(lumen_script::ScriptCommand::RemoveNode { node }))
}

/// `window.set_href`: navigate to a page path (`"settings"`, `"/user/7"`,
/// `"/"`), resolved by the longest existing `.lmn` prefix - not a URL
/// scheme. The same command as the script `window::set_href` and `page()`.
/// Thread-safe.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_window_set_href(path: *const c_char) -> LumenStatus {
    catch(|| {
        let path = match ffi_selector(path, "lumen_window_set_href") {
            Ok(s) => s,
            Err(status) => return status,
        };
        lumen_core::nav::navigate(path);
        LumenStatus::Ok
    })
}

/// `window.reload`: re-navigate to the current page. Thread-safe.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_window_reload() -> LumenStatus {
    catch(|| {
        lumen_core::nav::navigate(lumen_core::nav::current());
        LumenStatus::Ok
    })
}

/// A window handle: the window entity's packed bits, like [`LumenNode`].
/// [`LUMEN_WINDOW_CURRENT`] names the current window: the window of the
/// event being handled, else the primary window.
pub type LumenWindow = u64;

/// The current window: the window of the event being handled, else the
/// primary window.
pub const LUMEN_WINDOW_CURRENT: LumenWindow = 0;

/// Resolve `window` to the window a call applies to: [`LUMEN_WINDOW_CURRENT`]
/// is the window of the event being handled, else the primary window (`0`
/// before the app has one); any other handle must name a window that is
/// open.
fn ffi_window(window: LumenWindow, ctx: &str) -> Result<u64, LumenStatus> {
    if window == LUMEN_WINDOW_CURRENT {
        return Ok(lumen_core::window_state::current());
    }
    lumen_core::window_state::resolve(window).ok_or_else(|| {
        set_last_error(format!("{ctx}: no window with handle {window}"));
        LumenStatus::ErrInvalidHandle
    })
}

/// `window.set_title`: ask for a new title. The window backend applies it
/// after the tick; [`lumen_window_title`] reports the title the window has.
/// Thread-safe.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_window_set_title(
    window: LumenWindow,
    title: *const c_char,
) -> LumenStatus {
    catch(|| {
        let window = match ffi_window(window, "lumen_window_set_title") {
            Ok(w) => w,
            Err(status) => return status,
        };
        let title = match ffi_selector(title, "lumen_window_set_title") {
            Ok(s) => s,
            Err(status) => return status,
        };
        push_dom(lumen_script::ScriptCommand::WindowSetTitle { window, title })
    })
}

/// `window.title`: read the title the window has into `buf` (UTF-8 +
/// trailing NUL), following the shared string-out convention: on success
/// `*out_len` (when non-null) is the byte length excluding the NUL; when
/// `buf` is null or too small, `*out_len` is set to the required capacity
/// and [`LumenStatus::ErrBufferTooSmall`] is returned. Thread-safe.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_window_title(
    window: LumenWindow,
    buf: *mut c_char,
    buf_len: usize,
    out_len: *mut usize,
) -> LumenStatus {
    catch(|| {
        let window = match ffi_window(window, "lumen_window_title") {
            Ok(w) => w,
            Err(status) => return status,
        };
        write_string_out(
            &lumen_core::window_state::title_of(window),
            buf,
            buf_len,
            out_len,
        )
    })
}

/// `window.set_size`: ask for a new inner size in logical pixels. The window
/// manager may refuse or adjust it; [`lumen_window_size`] reports the size
/// the window has. A size that is not two positive finite numbers returns
/// [`LumenStatus::ErrBadArg`]. Thread-safe.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_window_set_size(
    window: LumenWindow,
    width: f32,
    height: f32,
) -> LumenStatus {
    catch(|| {
        let window = match ffi_window(window, "lumen_window_set_size") {
            Ok(w) => w,
            Err(status) => return status,
        };
        if !lumen_core::window_backend::is_window_size(width, height) {
            set_last_error(format!(
                "lumen_window_set_size: {width} x {height} is not a window size"
            ));
            return LumenStatus::ErrBadArg;
        }
        push_dom(lumen_script::ScriptCommand::WindowSetSize {
            window,
            width,
            height,
        })
    })
}

/// `window.size`: the window's inner size in logical pixels, written to
/// `*width` and `*height`. Thread-safe.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_window_size(
    window: LumenWindow,
    width: *mut f32,
    height: *mut f32,
) -> LumenStatus {
    catch(|| {
        let window = match ffi_window(window, "lumen_window_size") {
            Ok(w) => w,
            Err(status) => return status,
        };
        if width.is_null() || height.is_null() {
            set_last_error("lumen_window_size: null out");
            return LumenStatus::ErrBadArg;
        }
        let (w, h) = lumen_core::window_state::size_of(window);
        unsafe {
            *width = w;
            *height = h;
        }
        LumenStatus::Ok
    })
}

/// `window.dpr`: the window's device-pixel ratio, written to `*out`.
/// Thread-safe.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_window_dpr(window: LumenWindow, out: *mut f32) -> LumenStatus {
    catch(|| {
        let window = match ffi_window(window, "lumen_window_dpr") {
            Ok(w) => w,
            Err(status) => return status,
        };
        if out.is_null() {
            set_last_error("lumen_window_dpr: null out");
            return LumenStatus::ErrBadArg;
        }
        unsafe { *out = lumen_core::window_state::dpr_of(window) };
        LumenStatus::Ok
    })
}

/// `window.close`: close the window through the same veto path its close
/// button takes, so a [`lumen_app_on_close`] hook (or a script's `on_close`)
/// can keep it open. Closing the primary window ends the app. Thread-safe.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_window_close(window: LumenWindow) -> LumenStatus {
    catch(|| {
        let window = match ffi_window(window, "lumen_window_close") {
            Ok(w) => w,
            Err(status) => return status,
        };
        push_dom(lumen_script::ScriptCommand::WindowClose { window })
    })
}

/// `app.quit`: ask the running app to quit. Every window is asked to close,
/// and a veto from any close hook cancels the quit. Thread-safe; takes no
/// [`LumenApp`] because [`lumen_app_run`] consumes the handle.
#[unsafe(no_mangle)]
pub extern "C" fn lumen_app_quit() -> LumenStatus {
    catch(|| push_dom(lumen_script::ScriptCommand::AppQuit))
}

/// `history.go(delta)`: step `delta` entries (negative back, positive
/// forward) through the in-memory history stack. Thread-safe.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_history_go(delta: c_int) -> LumenStatus {
    catch(|| {
        for _ in 0..delta.unsigned_abs() {
            if delta < 0 {
                lumen_core::nav::back();
            } else {
                lumen_core::nav::forward();
            }
        }
        LumenStatus::Ok
    })
}

/// `document.create(tag)`: a fresh detached element with markup tag `tag`,
/// its handle written to `*out`. The handle is usable at once; attach the
/// node with [`lumen_node_append`] / [`lumen_node_insert_before`], and it
/// shows on the tick the commands apply. Thread-safe.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_document_create(
    tag: *const c_char,
    out: *mut LumenNode,
) -> LumenStatus {
    catch(|| {
        if out.is_null() {
            set_last_error("lumen_document_create: null out");
            return LumenStatus::ErrBadArg;
        }
        let tag = match ffi_selector(tag, "lumen_document_create") {
            Ok(s) => s,
            Err(status) => return status,
        };
        let (handle, cmd) = lumen_script::node_query::build_spawn(&tag);
        unsafe { *out = handle };
        push_dom(cmd)
    })
}

// ============================================================
// Dynamic DOM events (phase 4), over the C-ABI.
//
// Register a C callback + user data against a node and event type with
// `lumen_on`; unbind with `lumen_off`. During capture -> target -> bubble
// propagation the runtime invokes the callback, passing a `LumenEvent` with
// the scalar fields; the string fields (type / key / value) and the
// propagation controls are reached through the accessor functions, which
// read + mutate the current event. Unlike the mutators, `lumen_on` registers
// synchronously (the callback lives in a process-global binding registry the
// dispatcher shares) so no `LumenApp` handle or command drain is involved.
// ============================================================

/// Off token returned by [`lumen_on`]; pass to [`lumen_off`] to unbind.
pub type LumenEventToken = u64;

/// Scalar snapshot of the event delivered to a [`LumenEventFn`]. The string
/// fields (type / key / value) are read separately via [`lumen_event_type`] /
/// [`lumen_event_key`] / [`lumen_event_value`]. `#[repr(C)]` (never packed):
/// the fields are naturally aligned.
#[repr(C)]
pub struct LumenEvent {
    /// Target node (packed handle).
    pub target: LumenNode,
    /// Node whose handler is currently running (packed handle).
    pub current_target: LumenNode,
    /// Pointer x relative to the target, logical pixels.
    pub local_x: f64,
    /// Pointer y relative to the target, logical pixels.
    pub local_y: f64,
    /// Pointer x in window coordinates, logical pixels.
    pub client_x: f64,
    /// Pointer y in window coordinates, logical pixels.
    pub client_y: f64,
    /// Wheel delta x, logical pixels.
    pub delta_x: f64,
    /// Wheel delta y, logical pixels.
    pub delta_y: f64,
    /// Pointer button (`0` primary, `1` middle, `2` secondary, `-1` none).
    pub button: i64,
    /// Shift held (`0` / `1`).
    pub shift: u8,
    /// Control held (`0` / `1`).
    pub ctrl: u8,
    /// Alt held (`0` / `1`).
    pub alt: u8,
    /// Super / Cmd held (`0` / `1`).
    pub super_: u8,
    /// The pointer's id; the mouse is `1` (ABI 0.15).
    pub pointer_id: u64,
    /// Normalized pressure, `0` to `1`.
    pub pressure: f64,
    /// Normalized barrel pressure, `-1` to `1`.
    pub tangential_pressure: f64,
    /// Pen tilt toward the right, degrees.
    pub tilt_x: f64,
    /// Pen tilt toward the user, degrees.
    pub tilt_y: f64,
    /// Pen rotation about its axis, degrees.
    pub twist: f64,
    /// Contact width, logical pixels.
    pub width: f64,
    /// Contact height, logical pixels.
    pub height: f64,
    /// Buttons held, as a web `buttons` mask (`1` primary, `2` secondary,
    /// `4` middle, `8` back, `16` forward, `32` eraser).
    pub buttons: u32,
    /// The device: `0` mouse, `1` pen, `2` touch.
    pub pointer_type: u8,
    /// The primary pointer of its kind (`0` / `1`).
    pub is_primary: u8,
    /// How far the pointer moved across since its previous move, logical
    /// pixels; the raw device motion under a pointer lock (ABI 0.18).
    pub movement_x: f64,
    /// How far the pointer moved down since its previous move (ABI 0.18).
    pub movement_y: f64,
    /// The unit a wheel reported its delta in before it was converted to
    /// pixels, the DOM `deltaMode`: `0` pixels, `1` lines, `2` pages
    /// (ABI 0.19).
    pub delta_mode: u32,
}

/// C callback invoked when a bound event fires. `event` is borrowed for the
/// duration of the call; copy anything retained. `user_data` is the pointer
/// passed to [`lumen_on`].
pub type LumenEventFn = unsafe extern "C" fn(event: *const LumenEvent, user_data: *mut c_void);

/// A C event callback with its user data and release. The pointers are only
/// dereferenced on the dispatch thread; the binding registry holds it behind
/// the `Arc` the dispatcher clones, so the release runs after the last call.
struct CEventCallback {
    callback: LumenEventFn,
    release: Release,
}

/// Build the scalar [`LumenEvent`] from the current-event cell.
fn current_lumen_event() -> LumenEvent {
    use lumen_script::event;
    let (lx, ly) = event::event_position_local();
    let (cx, cy) = event::event_position_client();
    let (dx, dy) = event::event_delta();
    let (shift, ctrl, alt, super_) = event::event_modifiers();
    let pointer = event::event_pointer();
    LumenEvent {
        target: event::event_target(),
        current_target: event::event_current_target(),
        local_x: lx,
        local_y: ly,
        client_x: cx,
        client_y: cy,
        delta_x: dx,
        delta_y: dy,
        button: event::event_button(),
        shift: shift as u8,
        ctrl: ctrl as u8,
        alt: alt as u8,
        super_: super_ as u8,
        pointer_id: pointer.id,
        pressure: f64::from(pointer.pressure),
        tangential_pressure: f64::from(pointer.tangential_pressure),
        tilt_x: f64::from(pointer.tilt_x),
        tilt_y: f64::from(pointer.tilt_y),
        twist: f64::from(pointer.twist),
        width: f64::from(pointer.width),
        height: f64::from(pointer.height),
        buttons: pointer.buttons,
        pointer_type: match pointer.kind {
            lumen_core::input::PointerKind::Mouse => 0,
            lumen_core::input::PointerKind::Pen => 1,
            lumen_core::input::PointerKind::Touch => 2,
        },
        is_primary: pointer.is_primary as u8,
        movement_x: f64::from(pointer.movement.x),
        movement_y: f64::from(pointer.movement.y),
        delta_mode: event::event_delta_mode().dom_code(),
    }
}

/// Ask for the pointer to be locked to `node` (the web's
/// `requestPointerLock`). Granted only to the focused node during or just
/// after a key or button press; the answer arrives as a `pointerlockchange`
/// or `pointerlockerror` event on the node. Thread-safe.
#[unsafe(no_mangle)]
pub extern "C" fn lumen_node_request_pointer_lock(node: LumenNode) -> LumenStatus {
    catch(|| {
        lumen_script::event::request_pointer_lock(node);
        LumenStatus::Ok
    })
}

/// Release the pointer lock, whoever holds it (the web's
/// `exitPointerLock`). Thread-safe.
#[unsafe(no_mangle)]
pub extern "C" fn lumen_exit_pointer_lock() -> LumenStatus {
    catch(|| {
        lumen_script::event::exit_pointer_lock();
        LumenStatus::Ok
    })
}

/// The node holding the pointer lock, or `0` for none (the web's
/// `pointerLockElement`). Thread-safe.
#[unsafe(no_mangle)]
pub extern "C" fn lumen_pointer_lock_element() -> LumenNode {
    catch_val(0u64, lumen_script::event::pointer_lock_element)
}

/// Send pointer `pointer_id`'s events to `node` until its last button comes
/// up, wherever the pointer goes (the web's `setPointerCapture`). Takes
/// effect at the pointer's next event, which `gotpointercapture` precedes;
/// does nothing while the pointer has no button held. Thread-safe.
#[unsafe(no_mangle)]
pub extern "C" fn lumen_node_set_pointer_capture(node: LumenNode, pointer_id: u64) -> LumenStatus {
    catch(|| {
        lumen_script::event::set_pointer_capture(node, pointer_id);
        LumenStatus::Ok
    })
}

/// Give pointer `pointer_id` back to hit testing, when `node` holds it (the
/// web's `releasePointerCapture`). Thread-safe.
#[unsafe(no_mangle)]
pub extern "C" fn lumen_node_release_pointer_capture(
    node: LumenNode,
    pointer_id: u64,
) -> LumenStatus {
    catch(|| {
        lumen_script::event::release_pointer_capture(node, pointer_id);
        LumenStatus::Ok
    })
}

/// Whether `node` holds pointer `pointer_id` (`1`) or not (`0`), written to
/// `*out` (the web's `hasPointerCapture`). Counts a capture set during the
/// running handler. Thread-safe.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_node_has_pointer_capture(
    node: LumenNode,
    pointer_id: u64,
    out: *mut c_int,
) -> LumenStatus {
    catch(|| {
        if out.is_null() {
            set_last_error("lumen_node_has_pointer_capture: null out");
            return LumenStatus::ErrBadArg;
        }
        let held = lumen_script::event::has_pointer_capture(node, pointer_id);
        // SAFETY: checked non-null above; the caller owns the pointee.
        unsafe { *out = held as c_int };
        LumenStatus::Ok
    })
}

/// Bind `callback` to `node` for `event_type`: any event the runtime raises
/// (`click`, `dblclick`, `contextmenu`, `input`, `change`, `keydown`,
/// `toggle`, the pointer and drag events, a module's custom event). `capture`
/// (non-zero) makes it a capture-phase listener. Returns an off token (`0` on
/// a bad argument); unbind with [`lumen_off`]. `free` (nullable) receives
/// `user_data` once the listener is unbound and no call of it is running.
/// Thread-safe.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_on(
    node: LumenNode,
    event_type: *const c_char,
    capture: c_int,
    callback: Option<LumenEventFn>,
    user_data: *mut c_void,
    free: Option<LumenFreeFn>,
) -> LumenEventToken {
    let release = Release {
        free,
        user_data: UserData::from_raw(user_data),
    };
    catch_val(0u64, move || {
        let Some(callback) = callback else {
            set_last_error("lumen_on: null callback");
            return 0;
        };
        let etype = match ffi_selector(event_type, "lumen_on") {
            Ok(s) => s,
            Err(_) => return 0,
        };
        let cb = CEventCallback { callback, release };
        let invoke: std::sync::Arc<dyn Fn() + Send + Sync> = std::sync::Arc::new(move || {
            // Whole-struct capture: edition-2021 closures would otherwise
            // copy the two fields out and drop `cb` - and run its release -
            // right here, while the binding is still registered.
            let cb = &cb;
            let ev = current_lumen_event();
            // SAFETY: invoked on the dispatch thread; `cb` outlives the call.
            unsafe { (cb.callback)(&ev, cb.release.user_data.as_ptr()) };
        });
        lumen_script::event::register_native_binding(node, etype, capture != 0, invoke)
    })
}

/// Unbind a callback previously registered with [`lumen_on`]. No-op for an
/// unknown token. Thread-safe; callable from inside the listener itself.
#[unsafe(no_mangle)]
pub extern "C" fn lumen_off(token: LumenEventToken) -> LumenStatus {
    catch(|| {
        lumen_script::event::unregister_binding(token);
        LumenStatus::Ok
    })
}

/// Copy the current event's type name into `buf` (string-out convention:
/// `*out_len` excludes the NUL; too-small returns
/// [`LumenStatus::ErrBufferTooSmall`] with the required capacity). Valid only
/// inside a [`LumenEventFn`] callback, on the thread that runs it: each
/// thread reads the event it is dispatching. Thread-safe.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_event_type(
    buf: *mut c_char,
    buf_len: usize,
    out_len: *mut usize,
) -> LumenStatus {
    catch(|| write_string_out(&lumen_script::event::event_type(), buf, buf_len, out_len))
}

/// Copy the current event's `key` (keyboard events) into `buf`. See
/// [`lumen_event_type`] for the convention. Thread-safe.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_event_key(
    buf: *mut c_char,
    buf_len: usize,
    out_len: *mut usize,
) -> LumenStatus {
    catch(|| write_string_out(&lumen_script::event::event_key(), buf, buf_len, out_len))
}

/// Copy the current event's `code` (keyboard events: where the key sits, by
/// its DOM name, such as `KeyW`) into `buf`. See [`lumen_event_type`] for the
/// convention. Thread-safe.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_event_code(
    buf: *mut c_char,
    buf_len: usize,
    out_len: *mut usize,
) -> LumenStatus {
    catch(|| write_string_out(&lumen_script::event::event_code(), buf, buf_len, out_len))
}

/// Copy the current event's `value` (input / change events) into `buf`. See
/// [`lumen_event_type`] for the convention. Thread-safe.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_event_value(
    buf: *mut c_char,
    buf_len: usize,
    out_len: *mut usize,
) -> LumenStatus {
    catch(|| write_string_out(&lumen_script::event::event_value(), buf, buf_len, out_len))
}

/// The current event's target node (packed handle), or `0` outside a
/// callback. Thread-safe.
#[unsafe(no_mangle)]
pub extern "C" fn lumen_event_target() -> LumenNode {
    catch_val(0u64, lumen_script::event::event_target)
}

/// The current event's `current_target` node (packed handle). Thread-safe.
#[unsafe(no_mangle)]
pub extern "C" fn lumen_event_current_target() -> LumenNode {
    catch_val(0u64, lumen_script::event::event_current_target)
}

/// Cancel the current event's default action (link navigation for `click`,
/// form submission for `submit`). Thread-safe.
#[unsafe(no_mangle)]
pub extern "C" fn lumen_event_prevent_default() -> LumenStatus {
    catch(|| {
        lumen_script::event::event_prevent_default();
        LumenStatus::Ok
    })
}

/// Stop the current event propagating to further nodes. Thread-safe.
#[unsafe(no_mangle)]
pub extern "C" fn lumen_event_stop_propagation() -> LumenStatus {
    catch(|| {
        lumen_script::event::event_stop_propagation();
        LumenStatus::Ok
    })
}

/// Stop the current event immediately: no further handlers run, on this node
/// or any other. Thread-safe.
#[unsafe(no_mangle)]
pub extern "C" fn lumen_event_stop_immediate_propagation() -> LumenStatus {
    catch(|| {
        lumen_script::event::event_stop_immediate_propagation();
        LumenStatus::Ok
    })
}

/// Write what the current event carries into `*out`: the detail map of a
/// module's custom event, a `rangechange`'s `first` / `last` item indices,
/// an empty map for any other built-in event. The caller owns
/// the value and releases it with [`lumen_value_free`]. Valid only inside a
/// [`LumenEventFn`] callback. Thread-safe.
///
/// # Safety
///
/// `out` must be null or point to writable storage for one [`LumenValue`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_event_detail(out: *mut LumenValue) -> LumenStatus {
    catch(|| {
        if out.is_null() {
            set_last_error("lumen_event_detail: out is null");
            return LumenStatus::ErrBadArg;
        }
        let detail = ScriptValue::Map(lumen_script::event::event_detail());
        // SAFETY: the caller hands writable storage for one value.
        unsafe { out.write(owned_lumen_value(&detail)) };
        LumenStatus::Ok
    })
}

/// Write the MIME kinds the current drag event carries into `*out`
/// (`text/plain`, `application/x-asset`, ...), in the order they were set;
/// an empty list for any other event. Release it with
/// [`lumen_strlist_free`]. Valid only inside a [`LumenEventFn`] callback.
/// Thread-safe.
///
/// # Safety
///
/// `out` must be null or point to writable storage for one [`LumenStrList`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_event_types(out: *mut LumenStrList) -> LumenStatus {
    catch(|| {
        if out.is_null() {
            set_last_error("lumen_event_types: out is null");
            return LumenStatus::ErrBadArg;
        }
        // SAFETY: the caller hands writable storage for one list.
        unsafe { *out = strlist_from(lumen_script::event::event_types()) };
        LumenStatus::Ok
    })
}

/// Copy what the current drag event carries under the MIME kind `kind` into
/// `buf`, as text; an empty string when it carries none. `kind` reads as the
/// web reads it: case and parameters do not count, and `text` / `url` stand
/// for `text/plain` / `text/uri-list`. See [`lumen_event_type`] for the
/// buffer convention. Thread-safe.
///
/// # Safety
///
/// `kind` must be null or a NUL-terminated string; `buf` / `out_len` follow
/// [`lumen_event_type`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_event_data(
    kind: *const c_char,
    buf: *mut c_char,
    buf_len: usize,
    out_len: *mut usize,
) -> LumenStatus {
    catch(|| {
        let kind = match ffi_selector(kind, "lumen_event_data") {
            Ok(s) => s,
            Err(status) => return status,
        };
        write_string_out(
            &lumen_script::event::event_get_data(&kind),
            buf,
            buf_len,
            out_len,
        )
    })
}

/// From a `dragstart` callback, put `value` in the drag under the MIME kind
/// `kind`, replacing what it carried there. A drop target's `accept` list
/// matches the kinds the drag ends up with. Returns
/// [`LumenStatus::ErrBadArg`] outside a `dragstart` callback. Thread-safe.
///
/// # Safety
///
/// `kind` and `value` must be null or NUL-terminated strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_event_set_data(
    kind: *const c_char,
    value: *const c_char,
) -> LumenStatus {
    catch(|| {
        let kind = match ffi_selector(kind, "lumen_event_set_data") {
            Ok(s) => s,
            Err(status) => return status,
        };
        let value = match ffi_selector(value, "lumen_event_set_data") {
            Ok(s) => s,
            Err(status) => return status,
        };
        if lumen_script::event::event_set_data(&kind, &value) {
            LumenStatus::Ok
        } else {
            set_last_error("lumen_event_set_data: only a dragstart callback fills the drag");
            LumenStatus::ErrBadArg
        }
    })
}

// ============================================================
// Calling the app's script functions (ABI 0.17).
// ============================================================

/// Call the script function `name` in namespace `ns` with `argc` arguments
/// at `argv`, and write what it returns into `*out`: every function a module
/// registers (`lumen_call("canvas", "fill_rect", ...)`), the portable
/// builtins, and the app's own. `ns` names the function's namespace as a
/// script writes it; null, `""` or `"lumen"` is the runtime's own, and
/// `"native"` is the embedder's. The arguments are checked against the
/// function's signature as a script's call is; commands the function issues
/// apply on the app's next tick. Callable from any thread once the app is
/// built, including from a callback.
///
/// `*out` is owned by the caller and released with [`lumen_value_free`]; pass
/// null to drop the result. Returns [`LumenStatus::ErrBadArg`] for a function
/// that does not exist or arguments that do not fit, and
/// [`LumenStatus::ErrScript`] when the function reports a failure; the
/// message is in [`lumen_last_error`].
///
/// # Safety
///
/// `ns` must be null or NUL-terminated UTF-8; `name` must be NUL-terminated
/// UTF-8; `argv` must point to `argc` initialized values (or be null when
/// `argc` is 0); `out` must be null or point to writable storage for one
/// [`LumenValue`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_call(
    ns: *const c_char,
    name: *const c_char,
    argc: u32,
    argv: *const LumenValue,
    out: *mut LumenValue,
) -> LumenStatus {
    catch(|| {
        // SAFETY: the caller hands NUL-terminated strings or null.
        let ns = match unsafe { opt_str(ns) } {
            Ok(ns) => ns.unwrap_or(""),
            Err(status) => return status,
        };
        let name = match unsafe { opt_str(name) } {
            Ok(Some(name)) => name,
            Ok(None) => {
                set_last_error("lumen_call: name is null");
                return LumenStatus::ErrBadArg;
            }
            Err(status) => return status,
        };
        if argv.is_null() && argc > 0 {
            set_last_error("lumen_call: argv is null");
            return LumenStatus::ErrBadArg;
        }
        let args: Vec<ScriptValue> = if argc == 0 {
            Vec::new()
        } else {
            // SAFETY: the caller hands `argc` initialized values at `argv`.
            unsafe { std::slice::from_raw_parts(argv, argc as usize) }
                .iter()
                .map(lumen_to_script_value)
                .collect()
        };
        let space = match ns {
            "" | "lumen" => lumen_script::ScriptNs::Builtin,
            "native" => lumen_script::ScriptNs::Extension,
            other => lumen_script::ScriptNs::Named(other.to_string()),
        };
        match lumen_script::call_script_fn(&space, name, &args) {
            Ok(value) => {
                if !out.is_null() {
                    // SAFETY: the caller hands writable storage or null.
                    unsafe { out.write(owned_lumen_value(&value)) };
                }
                LumenStatus::Ok
            }
            Err(e) => {
                let shown = if ns.is_empty() {
                    name.to_string()
                } else {
                    format!("{ns}::{name}")
                };
                set_last_error(format!("lumen_call {shown}: {e}"));
                match e {
                    lumen_script::ScriptCallError::Failed(_) => LumenStatus::ErrScript,
                    _ => LumenStatus::ErrBadArg,
                }
            }
        }
    })
}

/// Release a value Lumen wrote into `*value` ([`lumen_call`],
/// [`lumen_event_detail`]): its strings, arrays and maps, all the way down.
/// `*value` reads as nil afterwards, so a second call is harmless. Never call
/// it on a value the caller built itself.
///
/// # Safety
///
/// `value` must be null or point to a value Lumen wrote and nothing has
/// released yet.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_value_free(value: *mut LumenValue) {
    let _ = catch(|| {
        if !value.is_null() {
            // SAFETY: the caller hands a value Lumen wrote.
            unsafe {
                release_owned(*value);
                value.write(LumenValue {
                    kind: LumenKind::Nil,
                    as_: LumenValueData { integer: 0 },
                });
            }
        }
        LumenStatus::Ok
    });
}

/// A `&str` from a C string, `None` for null.
///
/// # Safety
///
/// `p` must be null or NUL-terminated.
unsafe fn opt_str<'a>(p: *const c_char) -> Result<Option<&'a str>, LumenStatus> {
    if p.is_null() {
        return Ok(None);
    }
    // SAFETY: the caller hands a NUL-terminated string.
    match unsafe { CStr::from_ptr(p) }.to_str() {
        Ok(s) => Ok(Some(s)),
        Err(_) => {
            set_last_error("string argument is not UTF-8");
            Err(LumenStatus::ErrBadArg)
        }
    }
}

/// A [`LumenValue`] that owns its strings, arrays and maps, for handing to C;
/// [`release_owned`] frees it.
fn owned_lumen_value(v: &ScriptValue) -> LumenValue {
    match v {
        ScriptValue::Unit => LumenValue {
            kind: LumenKind::Nil,
            as_: LumenValueData { integer: 0 },
        },
        ScriptValue::Bool(b) => LumenValue {
            kind: LumenKind::Bool,
            as_: LumenValueData {
                boolean: c_int::from(*b),
            },
        },
        ScriptValue::I64(i) => LumenValue {
            kind: LumenKind::Int,
            as_: LumenValueData { integer: *i },
        },
        ScriptValue::F64(f) => LumenValue {
            kind: LumenKind::Float,
            as_: LumenValueData { float_: *f },
        },
        ScriptValue::Str(s) => LumenValue {
            kind: LumenKind::String,
            as_: LumenValueData {
                string: owned_c_string(s),
            },
        },
        ScriptValue::Array(items) => {
            let items: Box<[LumenValue]> = items.iter().map(owned_lumen_value).collect();
            let len = items.len();
            LumenValue {
                kind: LumenKind::Array,
                as_: LumenValueData {
                    array: LumenArrayView {
                        items: Box::into_raw(items).cast::<LumenValue>(),
                        len,
                    },
                },
            }
        }
        ScriptValue::Map(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let entries: Box<[LumenMapEntry]> = keys
                .into_iter()
                .map(|k| LumenMapEntry {
                    key: owned_c_string(k),
                    value: owned_lumen_value(&map[k]),
                })
                .collect();
            let len = entries.len();
            LumenValue {
                kind: LumenKind::Map,
                as_: LumenValueData {
                    map: LumenMapView {
                        entries: Box::into_raw(entries).cast::<LumenMapEntry>(),
                        len,
                    },
                },
            }
        }
    }
}

/// A heap C string [`release_owned`] frees; an interior NUL ends it early.
fn owned_c_string(s: &str) -> *const c_char {
    let cut = s.split('\0').next().unwrap_or_default();
    CString::new(cut).unwrap_or_default().into_raw()
}

/// Free everything [`owned_lumen_value`] allocated for `v`.
///
/// # Safety
///
/// `v` must come from [`owned_lumen_value`] and not have been released.
unsafe fn release_owned(v: LumenValue) {
    // SAFETY (whole body): every pointer below was made by
    // `owned_lumen_value` with the matching `into_raw`, and the lengths are
    // the ones it recorded.
    unsafe {
        match v.kind {
            LumenKind::String if !v.as_.string.is_null() => {
                drop(CString::from_raw(v.as_.string.cast_mut()));
            }
            LumenKind::Array if !v.as_.array.items.is_null() => {
                let view = v.as_.array;
                let items = Box::from_raw(std::ptr::slice_from_raw_parts_mut(
                    view.items.cast_mut(),
                    view.len,
                ));
                for item in items.iter() {
                    release_owned(*item);
                }
            }
            LumenKind::Map if !v.as_.map.entries.is_null() => {
                let view = v.as_.map;
                let entries = Box::from_raw(std::ptr::slice_from_raw_parts_mut(
                    view.entries.cast_mut(),
                    view.len,
                ));
                for entry in entries.iter() {
                    if !entry.key.is_null() {
                        drop(CString::from_raw(entry.key.cast_mut()));
                    }
                    release_owned(entry.value);
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The typed-signal cache, the external property bus, the post-tick
    /// mirror, and the watcher registry are process-wide. Tests that touch
    /// them hold this lock: a drain run by one test midway through another
    /// moves values between the layers `typed_read` consults, and the
    /// other test reads a value it already overwrote.
    static SIGNAL_STATE: Mutex<()> = Mutex::new(());

    /// The last-error slot falls back to a process-wide global. Every test
    /// that drives a call into an error path writes it, so those tests and
    /// the one that reads the global back from a fresh thread hold this
    /// lock; otherwise another test's message lands between the write and
    /// the read.
    static LAST_ERROR: Mutex<()> = Mutex::new(());

    #[test]
    fn abi_version_is_packed_correctly() {
        let v = lumen_abi_version();
        assert_eq!(v >> 16, LUMEN_ABI_MAJOR);
        assert_eq!((v >> 8) & 0xff, LUMEN_ABI_MINOR);
        assert_eq!(v & 0xff, LUMEN_ABI_PATCH);
    }

    #[test]
    fn user_data_round_trips() {
        let mut x = 7u32;
        let raw = &mut x as *mut u32 as *mut c_void;
        let ud = UserData::from_raw(raw);
        assert_eq!(ud.as_ptr(), raw);
        let null = UserData::from_raw(ptr::null_mut());
        assert!(null.as_ptr().is_null());
    }

    #[test]
    fn last_error_thread_local_then_global() {
        let _last_error = LAST_ERROR.lock().unwrap_or_else(|e| e.into_inner());
        set_last_error("test message");
        let p = unsafe { lumen_last_error() };
        assert!(!p.is_null());
        let s = unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned();
        assert_eq!(s, "test message");

        // From a fresh thread the TLS is empty - the global fallback kicks in.
        let handle = std::thread::spawn(|| {
            let p = unsafe { lumen_last_error() };
            assert!(
                !p.is_null(),
                "global fallback should surface the prior thread's error"
            );
            let s = unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned();
            assert_eq!(s, "test message");
        });
        handle.join().unwrap();
    }

    #[test]
    fn classify_runtime_error_picks_specific_variant() {
        assert_eq!(
            classify_runtime_error("css parse failed"),
            LumenStatus::ErrCss
        );
        assert_eq!(
            classify_runtime_error("HTML XML error"),
            LumenStatus::ErrParse
        );
        assert_eq!(
            classify_runtime_error("asset PNG decode failed"),
            LumenStatus::ErrAsset
        );
        assert_eq!(
            classify_runtime_error("window surface create"),
            LumenStatus::ErrWindow
        );
        assert_eq!(
            classify_runtime_error("script error in on_click"),
            LumenStatus::ErrScript
        );
        assert_eq!(classify_runtime_error("file io"), LumenStatus::ErrIo);
        assert_eq!(
            classify_runtime_error("completely opaque thing"),
            LumenStatus::ErrRuntime
        );
    }

    #[test]
    fn a_flat_app_directory_is_a_path_error_not_a_css_error() {
        // The migration hint names the `.css` files to move, so reading the
        // message would classify the app's layout as a stylesheet failure.
        let err = RunError::Layout(lumen_runtime::app_layout::FlatLayout {
            dir: std::path::PathBuf::from("/apps/demo"),
            files: vec!["main.css".to_owned(), "main.lmn".to_owned()],
        });
        assert_eq!(classify_run_error(&err), LumenStatus::ErrBadPath);
    }

    #[test]
    fn typed_signal_int64_round_trips() {
        let _serial = SIGNAL_STATE.lock().unwrap_or_else(|e| e.into_inner());
        unsafe {
            let name = CString::new("typed_int_test").unwrap();
            assert_eq!(lumen_signal_set_int64(name.as_ptr(), 1234), LumenStatus::Ok);
            let mut out: i64 = 0;
            assert_eq!(
                lumen_signal_get_int64(name.as_ptr(), &mut out),
                LumenStatus::Ok
            );
            assert_eq!(out, 1234);
        }
    }

    #[test]
    fn typed_signal_float64_round_trips() {
        let _serial = SIGNAL_STATE.lock().unwrap_or_else(|e| e.into_inner());
        unsafe {
            let name = CString::new("typed_float_test").unwrap();
            assert_eq!(
                lumen_signal_set_float64(name.as_ptr(), 2.5),
                LumenStatus::Ok
            );
            let mut out: f64 = 0.0;
            assert_eq!(
                lumen_signal_get_float64(name.as_ptr(), &mut out),
                LumenStatus::Ok
            );
            assert_eq!(out, 2.5);
        }
    }

    #[test]
    fn typed_signal_bool_round_trips() {
        let _serial = SIGNAL_STATE.lock().unwrap_or_else(|e| e.into_inner());
        unsafe {
            let name = CString::new("typed_bool_test").unwrap();
            assert_eq!(lumen_signal_set_bool(name.as_ptr(), true), LumenStatus::Ok);
            let mut out = false;
            assert_eq!(
                lumen_signal_get_bool(name.as_ptr(), &mut out),
                LumenStatus::Ok
            );
            assert!(out);
        }
    }

    #[test]
    fn typed_signal_color_round_trips() {
        let _serial = SIGNAL_STATE.lock().unwrap_or_else(|e| e.into_inner());
        unsafe {
            let name = CString::new("typed_color_test").unwrap();
            let rgba = [0xffu8, 0x88, 0x00, 0xff];
            assert_eq!(
                lumen_signal_set_color(name.as_ptr(), rgba.as_ptr()),
                LumenStatus::Ok
            );
            let mut out = [0u8; 4];
            assert_eq!(
                lumen_signal_get_color(name.as_ptr(), out.as_mut_ptr()),
                LumenStatus::Ok
            );
            assert_eq!(out, rgba);
        }
    }

    #[test]
    fn typed_signal_get_missing_returns_err_bad_arg() {
        let _serial = SIGNAL_STATE.lock().unwrap_or_else(|e| e.into_inner());
        let _last_error = LAST_ERROR.lock().unwrap_or_else(|e| e.into_inner());
        unsafe {
            let name = CString::new("never_set_typed").unwrap();
            let mut out: i64 = -1;
            let s = lumen_signal_get_int64(name.as_ptr(), &mut out);
            assert_eq!(s, LumenStatus::ErrBadArg);
        }
    }

    #[test]
    fn lumen_status_message_returns_known_strings() {
        unsafe {
            let p = lumen_status_message(LumenStatus::Ok);
            assert!(!p.is_null());
            let s = CStr::from_ptr(p).to_str().unwrap();
            assert_eq!(s, "ok");
            let p2 = lumen_status_message(LumenStatus::ErrBadArg);
            let s2 = CStr::from_ptr(p2).to_str().unwrap();
            assert!(s2.contains("argument"));
        }
    }

    #[test]
    fn typed_setter_routes_through_external_property_bus() {
        let _serial = SIGNAL_STATE.lock().unwrap_or_else(|e| e.into_inner());
        // Round 4 closure: the typed FFI setters push a typed
        // `PropertyValue` through `lumen_core::property_store`'s external
        // bus. A synthetic drain (running the system against a fresh
        // `PropertyStore` resource) confirms the typed cell lands without
        // any stringify-on-write round-trip. The string setter takes the
        // same path, so it is asserted here rather than from a second
        // test: the bus is process-wide, and two tests draining it in
        // parallel would race for each other's entries.
        use lumen_core::prelude::Schedule;
        use lumen_core::prelude::World;
        use lumen_core::property_store::{
            PropertyKey, PropertyStore, PropertyValue, drain_external_properties,
            init_external_properties,
        };
        init_external_properties();
        unsafe {
            let name = CString::new("ffi_pre_run_int").unwrap();
            assert_eq!(lumen_signal_set_int64(name.as_ptr(), 7777), LumenStatus::Ok);
            let name = CString::new("ffi_pre_run_str").unwrap();
            let value = CString::new("seeded").unwrap();
            assert_eq!(
                lumen_signal_set_str(name.as_ptr(), value.as_ptr()),
                LumenStatus::Ok
            );
        }
        // Build a tiny world with just the property store and run the
        // drain system once. The synthetic schedule stands in for the
        // app's per-tick drain wiring.
        let mut world = World::new();
        world.insert_resource(PropertyStore::default());
        let mut schedule = Schedule::default();
        schedule.add_systems(drain_external_properties);
        schedule.run(&mut world);
        let store = world.resource::<PropertyStore>();
        let cell = store.get(&PropertyKey::Global(Arc::<str>::from("ffi_pre_run_int")));
        assert!(
            matches!(cell, Some(PropertyValue::I64(7777))),
            "typed FFI setter must land a PropertyValue::I64 in PropertyStore; got {cell:?}"
        );
        let cell = store.get(&PropertyKey::Global(Arc::<str>::from("ffi_pre_run_str")));
        assert!(
            matches!(cell, Some(PropertyValue::Str(s)) if &**s == "seeded"),
            "the string setter must land a PropertyValue::Str in PropertyStore; got {cell:?}"
        );
    }

    #[test]
    fn typed_read_sees_a_write_the_app_already_drained() {
        let _serial = SIGNAL_STATE.lock().unwrap_or_else(|e| e.into_inner());
        // The getters read the core's cross-thread mirror, which a setter
        // writes at once; draining the bus into a store (what the running
        // app does each tick) leaves the read-back intact.
        use lumen_core::prelude::{Schedule, World};
        use lumen_core::property_store::{PropertyStore, drain_external_properties};
        unsafe {
            let name = CString::new("ffi_drained_bool").unwrap();
            assert_eq!(lumen_signal_set_bool(name.as_ptr(), true), LumenStatus::Ok);
        }
        let mut world = World::new();
        world.insert_resource(PropertyStore::default());
        let mut schedule = Schedule::default();
        schedule.add_systems(drain_external_properties);
        schedule.run(&mut world);
        unsafe {
            let name = CString::new("ffi_drained_bool").unwrap();
            let mut out = false;
            assert_eq!(
                lumen_signal_get_bool(name.as_ptr(), &mut out),
                LumenStatus::Ok
            );
            assert!(out, "typed read must survive the drain");
        }
    }

    #[test]
    fn a_string_the_app_commits_reads_back() {
        let _serial = SIGNAL_STATE.lock().unwrap_or_else(|e| e.into_inner());
        // A string written inside the app (a script, a two-way binding)
        // lands in the store; the end-of-tick mirror copies it out, so
        // `lumen_signal_get_str` reads it.
        use lumen_core::prelude::{Schedule, World};
        use lumen_core::property_store::{
            PropertyStore, clear_property_store_dirty, mirror_property_store_to_typed_cache,
        };
        let mut world = World::new();
        let mut store = PropertyStore::default();
        store.set(
            global_key("app_written_str"),
            PropertyValue::Str(Arc::from("from the app")),
        );
        world.insert_resource(store);
        let mut schedule = Schedule::default();
        schedule.add_systems(bevy_ecs::schedule::IntoScheduleConfigs::chain((
            mirror_property_store_to_typed_cache,
            clear_property_store_dirty,
        )));
        schedule.run(&mut world);
        let name = CString::new("app_written_str").unwrap();
        let mut buf = [0 as c_char; 32];
        let mut len = 0usize;
        assert_eq!(
            unsafe { lumen_signal_get_str(name.as_ptr(), buf.as_mut_ptr(), buf.len(), &mut len) },
            LumenStatus::Ok
        );
        assert_eq!(
            unsafe { CStr::from_ptr(buf.as_ptr()) }.to_str().unwrap(),
            "from the app"
        );
    }

    extern "C" fn noop_watch(_name: *const c_char, _value: *const LumenValue, _ud: *mut c_void) {}

    #[test]
    fn signal_watch_registers_additively_and_unwatch_releases() {
        let _serial = SIGNAL_STATE.lock().unwrap_or_else(|e| e.into_inner());
        // Only the success path is exercised here: the null-argument paths
        // call `set_last_error`, which writes the process-global error slot
        // and would race the parallel `last_error_thread_local_then_global`
        // test. Null-rejection is covered in the headless integration binary
        // (a separate process with its own global state).
        static RELEASED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        extern "C" fn release(_ud: *mut c_void) {
            RELEASED.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        let name = CString::new("watch_reg_test").unwrap();
        let cb: LumenWatchFn = noop_watch;
        let first =
            unsafe { lumen_signal_watch(name.as_ptr(), Some(cb), ptr::null_mut(), Some(release)) };
        let second =
            unsafe { lumen_signal_watch(name.as_ptr(), Some(cb), ptr::null_mut(), Some(release)) };
        assert!(first != 0 && second != 0 && first != second);
        assert_eq!(
            signal_watchers()
                .lock()
                .unwrap()
                .get("watch_reg_test")
                .map(Vec::len),
            Some(2)
        );
        assert_eq!(lumen_signal_unwatch(first), LumenStatus::Ok);
        assert_eq!(RELEASED.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(lumen_signal_unwatch(second), LumenStatus::Ok);
        assert_eq!(RELEASED.load(std::sync::atomic::Ordering::SeqCst), 2);
        assert!(
            !signal_watchers()
                .lock()
                .unwrap()
                .contains_key("watch_reg_test")
        );
    }

    #[test]
    fn property_to_lumen_encodes_each_variant() {
        let mut keep: Option<CString> = None;
        assert_eq!(
            property_to_lumen(&PropertyValue::I64(7), &mut keep).kind,
            LumenKind::Int
        );
        assert_eq!(
            property_to_lumen(&PropertyValue::Bool(true), &mut keep).kind,
            LumenKind::Bool
        );
        assert_eq!(
            property_to_lumen(&PropertyValue::F64(1.5), &mut keep).kind,
            LumenKind::Float
        );
        let s = property_to_lumen(&PropertyValue::Str(Arc::<str>::from("hi")), &mut keep);
        assert_eq!(s.kind, LumenKind::String);
        assert!(keep.is_some());
        // Color packs into a LUMEN_INT as 0xRRGGBBAA.
        let c = property_to_lumen(
            &PropertyValue::Color(Color::rgba(1.0, 0.0, 0.0, 1.0)),
            &mut keep,
        );
        assert_eq!(c.kind, LumenKind::Int);
        assert_eq!(unsafe { c.as_.integer } & 0xff, 0xff); // alpha
        assert_eq!((unsafe { c.as_.integer } >> 24) & 0xff, 0xff); // red
    }

    #[test]
    fn status_codes_are_stable() {
        // Numeric stability for embedders. Adding variants is fine;
        // renumbering breaks ABI.
        assert_eq!(LumenStatus::Ok as u32, 0);
        assert_eq!(LumenStatus::ErrBadPath as u32, 1);
        assert_eq!(LumenStatus::ErrBadArg as u32, 2);
        assert_eq!(LumenStatus::ErrRuntime as u32, 3);
        assert_eq!(LumenStatus::ErrInternal as u32, 4);
        assert_eq!(LumenStatus::ErrParse as u32, 5);
        assert_eq!(LumenStatus::ErrCss as u32, 6);
        assert_eq!(LumenStatus::ErrAsset as u32, 7);
        assert_eq!(LumenStatus::ErrWindow as u32, 8);
        assert_eq!(LumenStatus::ErrScript as u32, 9);
        assert_eq!(LumenStatus::ErrIo as u32, 10);
        assert_eq!(LumenStatus::ErrInvalidHandle as u32, 11);
        assert_eq!(LumenStatus::ErrInvalidValue as u32, 12);
        assert_eq!(LumenStatus::ErrPanic as u32, 13);
        assert_eq!(LumenStatus::ErrBufferTooSmall as u32, 14);
    }

    #[test]
    fn typed_signal_str_round_trips() {
        let _serial = SIGNAL_STATE.lock().unwrap_or_else(|e| e.into_inner());
        let _last_error = LAST_ERROR.lock().unwrap_or_else(|e| e.into_inner());
        unsafe {
            let name = CString::new("ffi_get_str_test").unwrap();
            let value = CString::new("hello world").unwrap();
            assert_eq!(
                lumen_signal_set_str(name.as_ptr(), value.as_ptr()),
                LumenStatus::Ok
            );
            // Size query: null buffer reports the required capacity.
            let mut needed: usize = 0;
            assert_eq!(
                lumen_signal_get_str(name.as_ptr(), ptr::null_mut(), 0, &mut needed),
                LumenStatus::ErrBufferTooSmall
            );
            assert_eq!(needed, "hello world".len() + 1);
            // Fill.
            let mut buf = vec![0i8; needed];
            let mut out_len: usize = 0;
            assert_eq!(
                lumen_signal_get_str(name.as_ptr(), buf.as_mut_ptr(), buf.len(), &mut out_len),
                LumenStatus::Ok
            );
            assert_eq!(out_len, "hello world".len());
            let got = CStr::from_ptr(buf.as_ptr()).to_str().unwrap();
            assert_eq!(got, "hello world");
        }
    }

    #[test]
    fn clear_leaves_an_empty_string_signal() {
        let _serial = SIGNAL_STATE.lock().unwrap_or_else(|e| e.into_inner());
        unsafe {
            let name = CString::new("ffi_clear_str_test").unwrap();
            let value = CString::new("filled").unwrap();
            assert_eq!(
                lumen_signal_set_str(name.as_ptr(), value.as_ptr()),
                LumenStatus::Ok
            );
            assert_eq!(lumen_signal_clear(name.as_ptr()), LumenStatus::Ok);
            let mut out_len: usize = 0;
            let mut buf = [0i8; 8];
            assert_eq!(
                lumen_signal_get_str(name.as_ptr(), buf.as_mut_ptr(), buf.len(), &mut out_len),
                LumenStatus::Ok
            );
            assert_eq!(out_len, 0);
        }
    }

    #[test]
    fn typed_getters_reject_a_type_mismatch() {
        let _serial = SIGNAL_STATE.lock().unwrap_or_else(|e| e.into_inner());
        let _last_error = LAST_ERROR.lock().unwrap_or_else(|e| e.into_inner());
        unsafe {
            let name = CString::new("ffi_mismatch_test").unwrap();
            let value = CString::new("not a number").unwrap();
            assert_eq!(
                lumen_signal_set_str(name.as_ptr(), value.as_ptr()),
                LumenStatus::Ok
            );
            let mut out: i64 = 0;
            assert_eq!(
                lumen_signal_get_int64(name.as_ptr(), &mut out),
                LumenStatus::ErrBadArg
            );
        }
    }

    #[test]
    fn array_signal_round_trips() {
        let _serial = SIGNAL_STATE.lock().unwrap_or_else(|e| e.into_inner());
        unsafe {
            // Build a LUMEN_ARRAY of two LUMEN_MAP rows: [{name:"a"},{name:"b"}].
            let key = CString::new("name").unwrap();
            let va = CString::new("a").unwrap();
            let vb = CString::new("b").unwrap();
            let row0 = [LumenMapEntry {
                key: key.as_ptr(),
                value: LumenValue {
                    kind: LumenKind::String,
                    as_: LumenValueData {
                        string: va.as_ptr(),
                    },
                },
            }];
            let row1 = [LumenMapEntry {
                key: key.as_ptr(),
                value: LumenValue {
                    kind: LumenKind::String,
                    as_: LumenValueData {
                        string: vb.as_ptr(),
                    },
                },
            }];
            let items = [
                LumenValue {
                    kind: LumenKind::Map,
                    as_: LumenValueData {
                        map: LumenMapView {
                            entries: row0.as_ptr(),
                            len: 1,
                        },
                    },
                },
                LumenValue {
                    kind: LumenKind::Map,
                    as_: LumenValueData {
                        map: LumenMapView {
                            entries: row1.as_ptr(),
                            len: 1,
                        },
                    },
                },
            ];
            let arr = LumenValue {
                kind: LumenKind::Array,
                as_: LumenValueData {
                    array: LumenArrayView {
                        items: items.as_ptr(),
                        len: 2,
                    },
                },
            };
            let name = CString::new("ffi_array_test").unwrap();
            assert_eq!(lumen_signal_set_array(name.as_ptr(), &arr), LumenStatus::Ok);

            let mut out = LumenValue {
                kind: LumenKind::Nil,
                as_: LumenValueData { integer: 0 },
            };
            assert_eq!(
                lumen_signal_get_array(name.as_ptr(), &mut out),
                LumenStatus::Ok
            );
            assert_eq!(out.kind, LumenKind::Array);
            let rows = lumen_to_script_value(&out);
            lumen_value_free(&mut out);
            let ScriptValue::Array(rows) = rows else {
                panic!("an array signal reads back as an array");
            };
            assert_eq!(rows.len(), 2);
            let ScriptValue::Map(row) = &rows[1] else {
                panic!("a row reads back as a map");
            };
            assert!(matches!(row.get("name"), Some(ScriptValue::Str(v)) if v == "b"));
        }
    }

    /// A published script function is reachable by namespace and name; its
    /// arguments are checked, its result comes back as an owned tree that
    /// `lumen_value_free` releases, and its failures and the unknown names
    /// come back as statuses.
    #[test]
    fn lumen_call_reaches_a_published_function() {
        let _last_error = LAST_ERROR.lock().unwrap_or_else(|e| e.into_inner());
        use lumen_script::{ScriptFnRegistry, ScriptNs, ScriptTy};
        let mut registry = ScriptFnRegistry::default();
        registry.push(
            ScriptFn::new("pair")
                .ns(ScriptNs::Named("ffi_test".into()))
                .param("name", ScriptTy::Str)
                .param("n", ScriptTy::Int)
                .ret(ScriptTy::Any)
                .build(|cx| {
                    let n = cx.int_arg(1);
                    if n < 0 {
                        return Err("n is negative".into());
                    }
                    let mut map = HashMap::new();
                    map.insert("name".to_string(), ScriptValue::Str(cx.str_arg(0)));
                    map.insert(
                        "n".to_string(),
                        ScriptValue::Array(vec![ScriptValue::I64(n), ScriptValue::F64(0.5)]),
                    );
                    Ok(ScriptValue::Map(map))
                }),
        );
        lumen_script::publish_script_fns(&registry);

        let ns = CString::new("ffi_test").unwrap();
        let name = CString::new("pair").unwrap();
        let word = CString::new("hello").unwrap();
        let args = [
            LumenValue {
                kind: LumenKind::String,
                as_: LumenValueData {
                    string: word.as_ptr(),
                },
            },
            LumenValue {
                kind: LumenKind::Int,
                as_: LumenValueData { integer: 3 },
            },
        ];
        let mut out = LumenValue {
            kind: LumenKind::Nil,
            as_: LumenValueData { integer: 0 },
        };
        let status = unsafe { lumen_call(ns.as_ptr(), name.as_ptr(), 2, args.as_ptr(), &mut out) };
        assert_eq!(status, LumenStatus::Ok);
        assert_eq!(out.kind, LumenKind::Map);
        let back = lumen_to_script_value(&out);
        let ScriptValue::Map(map) = back else {
            panic!("a map came back");
        };
        assert_eq!(map["name"], ScriptValue::Str("hello".into()));
        assert_eq!(
            map["n"],
            ScriptValue::Array(vec![ScriptValue::I64(3), ScriptValue::F64(0.5)])
        );
        unsafe {
            lumen_value_free(&mut out);
            assert_eq!(out.kind, LumenKind::Nil, "released values read as nil");
            lumen_value_free(&mut out);
            lumen_value_free(ptr::null_mut());
        }

        let negative = [
            args[0],
            LumenValue {
                kind: LumenKind::Int,
                as_: LumenValueData { integer: -1 },
            },
        ];
        let status = unsafe {
            lumen_call(
                ns.as_ptr(),
                name.as_ptr(),
                2,
                negative.as_ptr(),
                ptr::null_mut(),
            )
        };
        assert_eq!(status, LumenStatus::ErrScript);
        let status = unsafe {
            lumen_call(
                ns.as_ptr(),
                name.as_ptr(),
                1,
                args.as_ptr(),
                ptr::null_mut(),
            )
        };
        assert_eq!(status, LumenStatus::ErrBadArg, "a missing argument");
        let other = CString::new("nope").unwrap();
        let status =
            unsafe { lumen_call(ns.as_ptr(), other.as_ptr(), 0, ptr::null(), ptr::null_mut()) };
        assert_eq!(status, LumenStatus::ErrBadArg, "an unknown function");
        let status =
            unsafe { lumen_call(ptr::null(), ptr::null(), 0, ptr::null(), ptr::null_mut()) };
        assert_eq!(status, LumenStatus::ErrBadArg, "no name");
    }

    /// The current event is one process-wide cell; the tests that set it
    /// take turns.
    static CURRENT_EVENT: Mutex<()> = Mutex::new(());

    /// A custom event's detail reaches a callback as an owned map; a
    /// built-in event's is an empty one.
    #[test]
    fn lumen_event_detail_reads_the_current_event() {
        let _event = CURRENT_EVENT.lock().unwrap_or_else(|e| e.into_inner());
        let _last_error = LAST_ERROR.lock().unwrap_or_else(|e| e.into_inner());
        let mut detail = HashMap::new();
        detail.insert("reason".to_string(), ScriptValue::Str("user".into()));
        lumen_script::event::set_current_event(lumen_script::event::EventData {
            event_type: "panelclose".into(),
            detail,
            ..Default::default()
        });
        let mut out = LumenValue {
            kind: LumenKind::Nil,
            as_: LumenValueData { integer: 0 },
        };
        assert_eq!(unsafe { lumen_event_detail(&mut out) }, LumenStatus::Ok);
        let mut expected = HashMap::new();
        expected.insert("reason".to_string(), ScriptValue::Str("user".into()));
        assert_eq!(lumen_to_script_value(&out), ScriptValue::Map(expected));
        unsafe { lumen_value_free(&mut out) };
        lumen_script::event::set_current_event(lumen_script::event::EventData::default());
        assert_eq!(unsafe { lumen_event_detail(&mut out) }, LumenStatus::Ok);
        assert_eq!(
            lumen_to_script_value(&out),
            ScriptValue::Map(HashMap::new())
        );
        unsafe { lumen_value_free(&mut out) };
        assert_eq!(
            unsafe { lumen_event_detail(ptr::null_mut()) },
            LumenStatus::ErrBadArg
        );
    }

    /// A drag event's payload reads by kind through the C ABI, and only a
    /// `dragstart` callback adds to it.
    #[test]
    fn lumen_event_drag_data_reads_and_writes_the_payload() {
        let _event = CURRENT_EVENT.lock().unwrap_or_else(|e| e.into_inner());
        let _last_error = LAST_ERROR.lock().unwrap_or_else(|e| e.into_inner());
        lumen_script::event::set_current_event(lumen_script::event::EventData {
            event_type: "dragstart".into(),
            data: "card-3".into(),
            ..Default::default()
        });
        let kind = CString::new("application/x-card").unwrap();
        let value = CString::new("3").unwrap();
        assert_eq!(
            unsafe { lumen_event_set_data(kind.as_ptr(), value.as_ptr()) },
            LumenStatus::Ok
        );
        let mut list = LumenStrList {
            ptr: ptr::null_mut(),
            len: 0,
        };
        assert_eq!(unsafe { lumen_event_types(&mut list) }, LumenStatus::Ok);
        let types: Vec<String> = (0..list.len)
            .map(|i| {
                unsafe { CStr::from_ptr(*list.ptr.add(i)) }
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        unsafe { lumen_strlist_free(list) };
        assert_eq!(types, ["text/plain", "application/x-card"]);
        let mut buf = [0 as c_char; 16];
        let mut len = 0usize;
        let text = CString::new("text").unwrap();
        assert_eq!(
            unsafe { lumen_event_data(text.as_ptr(), buf.as_mut_ptr(), buf.len(), &mut len) },
            LumenStatus::Ok
        );
        assert_eq!(
            unsafe { CStr::from_ptr(buf.as_ptr()) }.to_str().unwrap(),
            "card-3"
        );
        assert_eq!(
            unsafe { lumen_event_data(kind.as_ptr(), ptr::null_mut(), 0, &mut len) },
            LumenStatus::ErrBufferTooSmall
        );
        assert_eq!(len, 2, "the value and its NUL");

        lumen_script::event::set_current_event(lumen_script::event::EventData {
            event_type: "drop".into(),
            ..Default::default()
        });
        assert_eq!(
            unsafe { lumen_event_set_data(kind.as_ptr(), value.as_ptr()) },
            LumenStatus::ErrBadArg,
            "a drop cannot write"
        );
        assert_eq!(
            unsafe { lumen_event_data(ptr::null(), buf.as_mut_ptr(), buf.len(), &mut len) },
            LumenStatus::ErrBadArg
        );
        assert_eq!(
            unsafe { lumen_event_types(ptr::null_mut()) },
            LumenStatus::ErrBadArg
        );
        lumen_script::event::set_current_event(lumen_script::event::EventData::default());
    }

    /// A key event's physical key reads through `lumen_event_code`, and the
    /// pointer-lock calls answer.
    #[test]
    fn lumen_event_code_and_the_pointer_lock_calls() {
        let _event = CURRENT_EVENT.lock().unwrap_or_else(|e| e.into_inner());
        lumen_script::event::set_current_event(lumen_script::event::EventData {
            event_type: "keydown".into(),
            code: "KeyW".into(),
            ..Default::default()
        });
        let mut buf = [0 as c_char; 16];
        let mut len = 0usize;
        assert_eq!(
            unsafe { lumen_event_code(buf.as_mut_ptr(), buf.len(), &mut len) },
            LumenStatus::Ok
        );
        assert_eq!(len, 4);
        assert_eq!(unsafe { CStr::from_ptr(buf.as_ptr()) }.to_str(), Ok("KeyW"));
        lumen_script::event::set_current_event(lumen_script::event::EventData::default());
        assert_eq!(lumen_node_request_pointer_lock(7), LumenStatus::Ok);
        assert_eq!(lumen_exit_pointer_lock(), LumenStatus::Ok);
        assert_eq!(lumen_pointer_lock_element(), 0, "nothing granted a lock");
    }

    /// The page-script path end to end, in process: a ready hook binds a
    /// `click` listener by id, a click on the element reaches it on the tick
    /// it lands, and the listener's release runs once it is unbound; an
    /// array the app writes reads back through `lumen_signal_get_array`.
    #[test]
    fn a_ready_hook_binds_a_listener_that_hears_a_click() {
        use lumen_core::components::LumenId;
        use lumen_core::input::{ClickEvent, PointerButton};
        use lumen_core::prelude::Entity;
        use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

        let _serial = SIGNAL_STATE.lock().unwrap_or_else(|e| e.into_inner());
        let _events = CURRENT_EVENT.lock().unwrap_or_else(|e| e.into_inner());
        static CLICKS: AtomicUsize = AtomicUsize::new(0);
        static RELEASED: AtomicUsize = AtomicUsize::new(0);
        static TOKEN: AtomicU64 = AtomicU64::new(0);
        extern "C" fn on_click(_ev: *const LumenEvent, _ud: *mut c_void) {
            CLICKS.fetch_add(1, Ordering::SeqCst);
            // Unbinding from inside the listener defers the release until
            // the call has returned.
            assert_eq!(lumen_off(TOKEN.load(Ordering::SeqCst)), LumenStatus::Ok);
            assert_eq!(RELEASED.load(Ordering::SeqCst), 0);
        }
        extern "C" fn release(_ud: *mut c_void) {
            RELEASED.fetch_add(1, Ordering::SeqCst);
        }
        extern "C" fn ready(_ud: *mut c_void) {
            let id = CString::new("btn").unwrap();
            let mut node = 0;
            assert_eq!(
                unsafe { lumen_get_by_id(id.as_ptr(), &mut node) },
                LumenStatus::Ok
            );
            assert_ne!(node, 0, "the tree is queryable in the ready hook");
            let click = CString::new("click").unwrap();
            let token = unsafe {
                lumen_on(
                    node,
                    click.as_ptr(),
                    0,
                    Some(on_click),
                    ptr::null_mut(),
                    Some(release),
                )
            };
            TOKEN.store(token, Ordering::SeqCst);
        }

        let dir = std::env::temp_dir().join(format!("lumen_ffi_ready_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("lumen.toml"), "[mcp]\nport = 0\n").unwrap();
        std::fs::write(
            dir.join("src").join("main.lmn"),
            "<root>\n  <button id=\"btn\" text=\"Go\" />\n</root>\n",
        )
        .unwrap();
        let cdir = CString::new(dir.to_str().unwrap()).unwrap();
        let app = unsafe { lumen_app_new(cdir.as_ptr()) };
        assert!(!app.is_null());
        assert_eq!(
            unsafe { lumen_app_on_ready(app, Some(ready), ptr::null_mut()) },
            LumenStatus::Ok
        );
        let opts = build_run_options(*unsafe { Box::from_raw(app) });
        let (mut ecs, _window) = lumen_runtime::build_headless_app(opts).expect("app builds");
        for _ in 0..3 {
            ecs.tick();
        }
        assert_ne!(TOKEN.load(Ordering::SeqCst), 0, "the ready hook ran");

        let btn: Entity = {
            let mut q = ecs.world.query::<(Entity, &LumenId)>();
            q.iter(&ecs.world)
                .find(|(_, id)| id.0 == "btn")
                .map(|(e, _)| e)
                .expect("the button exists")
        };
        ecs.world.write_message(ClickEvent {
            entity: btn,
            position: Default::default(),
            button: PointerButton::Primary,
            local: None,
        });
        ecs.tick();
        assert_eq!(
            CLICKS.load(Ordering::SeqCst),
            1,
            "the listener heard the click"
        );
        assert_eq!(
            RELEASED.load(Ordering::SeqCst),
            1,
            "released after the call"
        );

        // An array written inside the app reaches the read-back cache and
        // the watchers on its name.
        static ROWS_SEEN: AtomicUsize = AtomicUsize::new(usize::MAX);
        extern "C" fn rows_watch(_name: *const c_char, value: *const LumenValue, _ud: *mut c_void) {
            let v = unsafe { &*value };
            assert_eq!(v.kind, LumenKind::Array);
            ROWS_SEEN.store(unsafe { v.as_.array.len }, Ordering::SeqCst);
        }
        let rows_name = CString::new("ffi_app_rows").unwrap();
        let watch = unsafe {
            lumen_signal_watch(rows_name.as_ptr(), Some(rows_watch), ptr::null_mut(), None)
        };
        let mut row = HashMap::new();
        row.insert("title".to_string(), "milk".to_string());
        ecs.world
            .resource_mut::<lumen_core::signals::ArraySignals>()
            .set("ffi_app_rows", vec![row]);
        ecs.tick();
        let name = CString::new("ffi_app_rows").unwrap();
        let mut out = LumenValue {
            kind: LumenKind::Nil,
            as_: LumenValueData { integer: 0 },
        };
        assert_eq!(
            unsafe { lumen_signal_get_array(name.as_ptr(), &mut out) },
            LumenStatus::Ok
        );
        let rows = lumen_to_script_value(&out);
        unsafe { lumen_value_free(&mut out) };
        let ScriptValue::Array(rows) = rows else {
            panic!("an array");
        };
        assert!(
            matches!(&rows[..], [ScriptValue::Map(m)] if m.get("title") == Some(&ScriptValue::Str("milk".into())))
        );
        assert_eq!(
            ROWS_SEEN.load(Ordering::SeqCst),
            1,
            "the array watcher fired"
        );
        assert_eq!(lumen_signal_unwatch(watch), LumenStatus::Ok);
        drop(ecs);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
