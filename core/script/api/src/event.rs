//! Host-neutral event object, binding registry, and propagation driver for
//! the dynamic DOM API (phase 4).
//!
//! `n.on("click", handler)` binds a handler to a node for an event type and
//! returns an off token; `off()` unbinds. Bindings live in a registry keyed
//! by token, one per app (a slot of its [`lumen_core::node::AppDom`]), so the
//! generic dispatcher and the C-ABI, which has no script host, share one
//! source of truth, and two apps in one process never see each other's. The handler itself is
//! either a closure held by the active [`crate::ScriptHost`] (keyed by the
//! same token) or a native Rust callback (the C-ABI / SDK path).
//!
//! During dispatch the driver publishes the event into a per-thread
//! current-event cell; a handler reads target / position / key / modifiers /
//! button / delta / value from it and mutates its `prevent_default` /
//! `stop_propagation` / `stop_immediate_propagation` flags through the free
//! functions here. A host may wrap those in a registered `Event` handle or
//! call them procedurally, as the C-ABI does.
//!
//! Propagation follows the DOM contract: capture from the root down to the
//! target, dispatch at the target, then bubble back up (for events that
//! bubble). `stop_propagation` halts movement to the next node after the
//! current node's handlers finish; `stop_immediate_propagation` also halts
//! the remaining handlers on the current node.

use lumen_core::node::{dom_slot, dom_slot_for_write};
use std::cell::RefCell;
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};

/// The full event payload delivered to a handler. Positional / key / button /
/// delta / value fields carry meaning only for the event types that produce
/// them (a `keydown` has `key` + modifiers, a `wheel` has `delta`, an
/// `input` / `change` has `value`, and so on); unused fields stay at their
/// defaults.
#[derive(Clone, Debug, Default)]
pub struct EventData {
    /// Event type name (`"click"`, `"keydown"`, `"wheel"`, ...).
    pub event_type: String,
    /// The node the event originally targeted (packed handle).
    pub target: u64,
    /// The node whose handler is currently running (packed handle). The
    /// driver updates this as it walks the propagation path.
    pub current_target: u64,
    /// Pointer position relative to the target's top-left, logical pixels.
    pub local: (f64, f64),
    /// Pointer position in window (client) coordinates, logical pixels.
    pub client: (f64, f64),
    /// Logical key for keyboard events (`"a"`, `"Enter"`, `"ArrowLeft"`).
    pub key: String,
    /// Physical key for keyboard events, the DOM `code` (`"KeyA"`,
    /// `"ShiftLeft"`); empty for other events.
    pub code: String,
    /// Shift held.
    pub shift: bool,
    /// Control held.
    pub ctrl: bool,
    /// Alt / Option held.
    pub alt: bool,
    /// Super / Cmd / Windows held.
    pub super_: bool,
    /// Pointer button, the web `button` code: `0` primary, `1` middle, `2`
    /// secondary, `3` back, `4` forward, `5` pen eraser, `-1` none (a move).
    pub button: i64,
    /// The pointer behind a pointer event: its id, device kind, held
    /// buttons and pen / touch readings, as the web `PointerEvent` has them.
    pub pointer: lumen_core::input::PointerData,
    /// Wheel scroll delta, logical pixels.
    pub delta: (f64, f64),
    /// The unit the wheel device reported [`Self::delta`] in, before it was
    /// converted to pixels.
    pub delta_mode: lumen_core::input::WheelDeltaMode,
    /// Text value for `input` / `change` events.
    pub value: String,
    /// What a custom event carries ([`crate::dom_events::CustomEvent`]), or
    /// a `rangechange`'s `first` / `last`; empty for the other built-in
    /// events.
    pub detail: std::collections::HashMap<String, crate::ScriptValue>,
    /// What a drag event carries, one value per MIME kind: the web's
    /// `DataTransfer`. Empty for every other event.
    pub data: lumen_os_dnd::mime::MimePayload,
    /// Set by `prevent_default`: the event's default action is cancelled.
    pub default_prevented: bool,
    /// Set by `stop_propagation`: no further nodes receive the event.
    pub propagation_stopped: bool,
    /// Set by `stop_immediate_propagation`: no further handlers run at all.
    pub immediate_stopped: bool,
}

// ---------------------------------------------------------------------------
// Current-event cell + accessors (read + mutated by handlers).
// ---------------------------------------------------------------------------

thread_local! {
    /// The event being dispatched on this thread. Dispatch and the handlers
    /// it runs share one call stack, so the cell is per thread: two apps
    /// dispatching on two threads at once each read their own event.
    static CURRENT_EVENT: RefCell<EventData> = RefCell::new(EventData::default());
}

fn read_current<R>(f: impl FnOnce(&EventData) -> R) -> R {
    CURRENT_EVENT.with(|c| f(&c.borrow()))
}

fn write_current<R>(f: impl FnOnce(&mut EventData) -> R) -> R {
    CURRENT_EVENT.with(|c| f(&mut c.borrow_mut()))
}

/// Publish `data` as the current event before invoking handlers.
pub fn set_current_event(data: EventData) {
    write_current(|g| *g = data);
}

/// Read the current event (cheap clone).
pub fn current_event() -> EventData {
    read_current(|g| g.clone())
}

/// Update the current event's `current_target` as the driver moves along
/// the propagation path.
pub fn set_current_target(node: u64) {
    write_current(|g| g.current_target = node);
}

/// `ev.target()`.
pub fn event_target() -> u64 {
    read_current(|g| g.target)
}

/// `ev.current_target()`.
pub fn event_current_target() -> u64 {
    read_current(|g| g.current_target)
}

/// `ev.type()`.
pub fn event_type() -> String {
    read_current(|g| g.event_type.clone())
}

/// Local position `(x, y)` (relative to the target).
pub fn event_position_local() -> (f64, f64) {
    read_current(|g| g.local)
}

/// Client position `(x, y)` (window coordinates).
pub fn event_position_client() -> (f64, f64) {
    read_current(|g| g.client)
}

/// `ev.key()`.
pub fn event_key() -> String {
    read_current(|g| g.key.clone())
}

/// `ev.code()`: the DOM `code` of a key event.
pub fn event_code() -> String {
    read_current(|g| g.code.clone())
}

/// `ev.movement_x()` / `ev.movement_y()`: how far the pointer moved since
/// its previous move, in logical pixels; the raw motion under a pointer
/// lock.
pub fn event_movement() -> (f64, f64) {
    read_current(|g| {
        (
            f64::from(g.pointer.movement.x),
            f64::from(g.pointer.movement.y),
        )
    })
}

/// `ev.modifiers()` as `(shift, ctrl, alt, super)`.
pub fn event_modifiers() -> (bool, bool, bool, bool) {
    read_current(|g| (g.shift, g.ctrl, g.alt, g.super_))
}

/// `ev.button()`.
pub fn event_button() -> i64 {
    read_current(|g| g.button)
}

/// The pointer behind the current pointer event: `ev.pointer_id()`,
/// `ev.pointer_type()`, `ev.pressure()`, `ev.tilt_x()` and the rest read
/// their field from this.
pub fn event_pointer() -> lumen_core::input::PointerData {
    read_current(|g| g.pointer)
}

/// `ev.delta()` as `(x, y)`.
pub fn event_delta() -> (f64, f64) {
    read_current(|g| g.delta)
}

/// `ev.delta_mode()`: the unit the wheel reported its distance in. Hosts
/// hand scripts its DOM `deltaMode` number ([`WheelDeltaMode::dom_code`]).
///
/// [`WheelDeltaMode::dom_code`]: lumen_core::input::WheelDeltaMode::dom_code
pub fn event_delta_mode() -> lumen_core::input::WheelDeltaMode {
    read_current(|g| g.delta_mode)
}

/// `ev.value()`.
pub fn event_value() -> String {
    read_current(|g| g.value.clone())
}

/// `ev.detail()`: what a custom event carries, or a `rangechange`'s
/// `first` / `last`; empty for the other built-in events.
pub fn event_detail() -> std::collections::HashMap<String, crate::ScriptValue> {
    read_current(|g| g.detail.clone())
}

/// `ev.types()`: the MIME kinds a drag event carries, in the order they were
/// set (`text/plain`, `application/x-asset`, ...); empty for other events.
pub fn event_types() -> Vec<String> {
    read_current(|g| {
        g.data
            .kinds
            .iter()
            .map(|(kind, _)| kind.essence().to_string())
            .collect()
    })
}

/// `ev.get_data(kind)`: the value a drag event carries under `kind`, as text;
/// `""` when it carries none. `kind` reads as the web reads it: case and
/// parameters do not count, and `text` / `url` stand for `text/plain` /
/// `text/uri-list`.
pub fn event_get_data(kind: &str) -> String {
    let kind = lumen_os_dnd::mime::MimeKind::from(kind);
    read_current(|g| {
        g.data
            .get(&kind)
            .map(|bytes| String::from_utf8_lossy(bytes).into_owned())
            .unwrap_or_default()
    })
}

/// `ev.set_data(kind, value)`: put `value` in the drag's payload under
/// `kind`, replacing what it carried there. Only a `dragstart` handler fills
/// the payload, as on the web; anywhere else this does nothing and answers
/// false.
pub fn event_set_data(kind: &str, value: &str) -> bool {
    write_current(|g| {
        if g.event_type != "dragstart" || kind.trim().is_empty() {
            return false;
        }
        g.data.set(
            lumen_os_dnd::mime::MimeKind::from(kind),
            value.as_bytes().to_vec(),
        );
        true
    })
}

/// `ev.prevent_default()`.
pub fn event_prevent_default() {
    write_current(|g| g.default_prevented = true);
}

/// `ev.stop_propagation()`.
pub fn event_stop_propagation() {
    write_current(|g| g.propagation_stopped = true);
}

/// `ev.stop_immediate_propagation()`. Implies `stop_propagation`.
pub fn event_stop_immediate_propagation() {
    write_current(|g| {
        g.propagation_stopped = true;
        g.immediate_stopped = true;
    });
}

fn is_propagation_stopped() -> bool {
    read_current(|g| g.propagation_stopped)
}

fn is_immediate_stopped() -> bool {
    read_current(|g| g.immediate_stopped)
}

// ---------------------------------------------------------------------------
// Binding registry.
// ---------------------------------------------------------------------------

/// How a bound handler is invoked at dispatch time.
#[derive(Clone)]
pub enum EventHandler {
    /// A closure held by the active [`crate::ScriptHost`], keyed by the
    /// binding's token. The generic dispatcher calls back into the host.
    Host,
    /// A native Rust callback (C-ABI / Rust SDK). Invoked directly; it reads
    /// the current event via the accessor free functions above.
    Native(Arc<dyn Fn() + Send + Sync>),
}

impl std::fmt::Debug for EventHandler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            EventHandler::Host => f.write_str("Host"),
            EventHandler::Native(_) => f.write_str("Native"),
        }
    }
}

/// One `n.on(type, handler)` binding.
#[derive(Clone, Debug)]
pub struct EventBinding {
    /// Unbind token (also the host's closure key).
    pub token: u64,
    /// Bound node (packed handle).
    pub node: u64,
    /// Event type this binding listens for.
    pub event_type: String,
    /// `true` = capture-phase listener; `false` = bubble / target listener.
    pub capture: bool,
    /// How to invoke the handler.
    pub handler: EventHandler,
}

static EVENT_TOKEN: AtomicU64 = AtomicU64::new(1);

/// The app's binding registry.
#[derive(Default)]
struct Bindings(RwLock<Vec<EventBinding>>);

/// Read the bindings of the app a lookup on this thread reads; nothing
/// when there is none.
fn read_bindings<R: Default>(f: impl FnOnce(&[EventBinding]) -> R) -> R {
    dom_slot::<Bindings>()
        .and_then(|slot| slot.0.read().ok().map(|b| f(&b)))
        .unwrap_or_default()
}

/// Change the bindings of the app a write on this thread goes to.
fn write_bindings<R: Default>(f: impl FnOnce(&mut Vec<EventBinding>) -> R) -> R {
    let slot = dom_slot_for_write::<Bindings>();
    let Ok(mut b) = slot.0.write() else {
        return R::default();
    };
    f(&mut b)
}

/// Mint a fresh, process-unique bind / off token (always `>= 1`).
pub fn mint_event_token() -> u64 {
    EVENT_TOKEN.fetch_add(1, Ordering::Relaxed)
}

/// Register a host-closure binding (token, node, type, capture). The host
/// holds the closure itself keyed by `token`.
pub fn register_host_binding(token: u64, node: u64, event_type: String, capture: bool) {
    register(EventBinding {
        token,
        node,
        event_type,
        capture,
        handler: EventHandler::Host,
    });
}

/// Register a native-callback binding (the C-ABI / SDK path). Returns the
/// token for the caller to hand back as the off token.
pub fn register_native_binding(
    node: u64,
    event_type: String,
    capture: bool,
    callback: Arc<dyn Fn() + Send + Sync>,
) -> u64 {
    let token = mint_event_token();
    register(EventBinding {
        token,
        node,
        event_type,
        capture,
        handler: EventHandler::Native(callback),
    });
    token
}

fn register(binding: EventBinding) {
    write_bindings(|b| {
        // A re-registered token replaces its prior binding (idempotent).
        b.retain(|e| e.token != binding.token);
        b.push(binding);
    });
}

/// Remove the binding for `token`, returning it when present.
pub fn unregister_binding(token: u64) -> Option<EventBinding> {
    write_bindings(|b| {
        let idx = b.iter().position(|e| e.token == token)?;
        Some(b.remove(idx))
    })
}

/// Drop every host-closure binding of the app. Called on host reset, and on
/// hot reload before the script re-runs and re-binds.
pub fn clear_host_bindings() {
    write_bindings(|b| b.retain(|e| !matches!(e.handler, EventHandler::Host)));
}

/// Remove every host-closure binding and return it, in registration order.
///
/// A hot reload takes the bindings out before it re-runs the script, then
/// hands the snapshot to [`restore_host_bindings`] so the ones the new script
/// did not re-bind keep firing. Native bindings are left in place; they belong
/// to the C-ABI / SDK caller, not to the script.
pub fn take_host_bindings() -> Vec<EventBinding> {
    write_bindings(|b| {
        let mut taken = Vec::new();
        b.retain(|e| {
            if matches!(e.handler, EventHandler::Host) {
                taken.push(e.clone());
                false
            } else {
                true
            }
        });
        taken
    })
}

/// Carry `prior` bindings forward past a hot reload, and report the tokens
/// that were dropped instead.
///
/// A prior binding is dropped when the reloaded script already bound the same
/// node, event type, and phase; the new binding is the one that matches the
/// new source. Every other prior binding is re-registered, so a handler bound
/// from `on_start` (which the runtime fires once, at app construction) still
/// fires after a reload. The returned tokens are the dropped ones, for the
/// caller to purge from its own handler map.
///
/// Carried bindings go back in front of the new ones, preserving the order
/// handlers ran in before the reload.
pub fn restore_host_bindings(prior: Vec<EventBinding>) -> Vec<u64> {
    write_bindings(|b| {
        let mut dropped = Vec::new();
        let mut carried = Vec::new();
        for e in prior {
            let superseded = b.iter().any(|n| {
                n.node == e.node && n.event_type == e.event_type && n.capture == e.capture
            });
            if superseded {
                dropped.push(e.token);
            } else {
                carried.push(e);
            }
        }
        carried.append(b);
        *b = carried;
        dropped
    })
}

/// Drop all of the app's bindings, and every pointer capture with them (a
/// reset).
pub fn clear_all_bindings() {
    write_bindings(Vec::clear);
    clear_pointer_captures();
}

/// Snapshot of the bindings for `event_type`, in registration order.
fn bindings_for(event_type: &str) -> Vec<EventBinding> {
    read_bindings(|b| {
        b.iter()
            .filter(|e| e.event_type == event_type)
            .cloned()
            .collect()
    })
}

/// Whether any binding exists for `event_type` (fast dispatch gate).
pub fn has_bindings_for(event_type: &str) -> bool {
    read_bindings(|b| b.iter().any(|e| e.event_type == event_type))
}

// ---------------------------------------------------------------------------
// Default-action coordination.
//
// Two events have a default action a handler can cancel. `click`'s is link
// navigation (a `<a href>` click navigates the active page), run by the
// runtime's `navigate_on_anchor_click`; `contextmenu`'s is the menu the
// browser would open on a page. The dispatcher records here which targets had
// their default cancelled, per event type, so whoever runs the default can
// skip them. The set is the app's own, and is cleared at the start of each of
// its dispatch passes.
// ---------------------------------------------------------------------------

/// The app's default-prevented `(event type, target)` pairs.
#[derive(Default)]
struct PreventedDefaults(RwLock<HashSet<(String, u64)>>);

/// Reset the per-tick prevented-default set. The dispatcher calls this before
/// processing a tick's events.
pub fn clear_prevented_defaults() {
    if let Ok(mut s) = dom_slot_for_write::<PreventedDefaults>().0.write() {
        s.clear();
    }
}

/// Record that an `event_type` event on `target` (packed handle) had its
/// default action cancelled via `prevent_default`.
pub fn mark_default_prevented(event_type: &str, target: u64) {
    if let Ok(mut s) = dom_slot_for_write::<PreventedDefaults>().0.write() {
        s.insert((event_type.to_string(), target));
    }
}

/// Whether an `event_type` event on `target` (packed handle) was
/// default-prevented this tick. The anchor-navigation executor asks this for
/// `click`, and a page asks it for `contextmenu` before the browser opens its
/// own menu.
pub fn is_default_prevented(event_type: &str, target: u64) -> bool {
    dom_slot::<PreventedDefaults>().is_some_and(|slot| {
        slot.0
            .read()
            .is_ok_and(|s| s.contains(&(event_type.to_string(), target)))
    })
}

/// Whether `event_type` has a default action a handler can cancel.
pub fn has_default_action(event_type: &str) -> bool {
    matches!(event_type, "click" | "contextmenu")
}

// ---------------------------------------------------------------------------
// Event-type metadata.
// ---------------------------------------------------------------------------

/// Whether `event_type` bubbles (fires bubble-phase handlers on ancestors
/// after the target). Mirrors the DOM: `focus` / `blur`, pointer
/// `enter` / `leave`, and `scroll` do not bubble; neither do `rangechange`,
/// which is about the one list it fires on, and a popover's `beforetoggle` and
/// `toggle`. Everything else does, the drag events included.
pub fn event_bubbles(event_type: &str) -> bool {
    !matches!(
        event_type,
        "focus"
            | "blur"
            | "pointerenter"
            | "pointerleave"
            | "scroll"
            | "rangechange"
            | "beforetoggle"
            | "toggle"
    )
}

// ---------------------------------------------------------------------------
// Propagation driver.
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
enum Phase {
    Capture,
    Target,
    Bubble,
}

/// Drive a full capture -> target -> bubble dispatch for `data`.
///
/// `ancestors_root_first` is the target's ancestor chain packed-handle list,
/// ordered root-first and EXCLUDING the target itself. Capture handlers on
/// those ancestors fire top-down, then all handlers on the target, then (for
/// a bubbling event) bubble handlers on the ancestors bottom-up. `invoke_host`
/// runs a host-closure binding by token; native bindings are invoked
/// directly. Returns the final [`EventData`] so the caller can read the
/// `default_prevented` flag and apply (or skip) the default action.
pub fn dispatch(
    data: EventData,
    ancestors_root_first: &[u64],
    bubbles: bool,
    mut invoke_host: impl FnMut(u64),
) -> EventData {
    let etype = data.event_type.clone();
    let target = data.target;
    set_current_event(data);

    let all = bindings_for(&etype);
    if all.is_empty() {
        return current_event();
    }

    let mut plan: Vec<(u64, Phase)> = Vec::new();
    for &n in ancestors_root_first {
        plan.push((n, Phase::Capture));
    }
    plan.push((target, Phase::Target));
    if bubbles {
        for &n in ancestors_root_first.iter().rev() {
            plan.push((n, Phase::Bubble));
        }
    }

    'outer: for (node, phase) in plan {
        set_current_target(node);
        for b in all.iter().filter(|b| b.node == node) {
            let want = match phase {
                Phase::Capture => b.capture,
                Phase::Bubble => !b.capture,
                Phase::Target => true,
            };
            if !want {
                continue;
            }
            match &b.handler {
                EventHandler::Native(f) => f(),
                EventHandler::Host => invoke_host(b.token),
            }
            if is_immediate_stopped() {
                break 'outer;
            }
        }
        if is_propagation_stopped() {
            break;
        }
    }

    current_event()
}

// ---------------------------------------------------------------------------
// Pointer capture.
//
// ---------------------------------------------------------------------------
// Pointer lock: `node.request_pointer_lock()` / `document::exit_pointer_lock()`.
// ---------------------------------------------------------------------------

/// The app's pointer-lock asks, oldest first, and the node holding the lock
/// (`0` for none).
#[derive(Default)]
struct PointerLock {
    asks: Mutex<Vec<Option<u64>>>,
    element: AtomicU64,
}

fn ask_pointer_lock(ask: Option<u64>) {
    dom_slot_for_write::<PointerLock>()
        .asks
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(ask);
}

/// `node.request_pointer_lock()`: ask for the pointer to be locked to
/// `node`. The input layer decides on the next tick; the answer arrives as a
/// `pointerlockchange` or `pointerlockerror` event on the node. Thread-safe.
pub fn request_pointer_lock(node: u64) {
    // A page has the browser's own pointer lock, which the web build does
    // not reach; the ask is dropped there.
    if cfg!(target_arch = "wasm32") {
        return;
    }
    ask_pointer_lock(Some(node));
}

/// `document::exit_pointer_lock()`: release the pointer lock, whoever holds
/// it. Thread-safe.
pub fn exit_pointer_lock() {
    if cfg!(target_arch = "wasm32") {
        return;
    }
    ask_pointer_lock(None);
}

/// The asks made since the last call, oldest first.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn take_pointer_lock_asks() -> Vec<Option<u64>> {
    dom_slot::<PointerLock>()
        .map(|slot| std::mem::take(&mut *slot.asks.lock().unwrap_or_else(|e| e.into_inner())))
        .unwrap_or_default()
}

/// The handle behind `document::pointer_lock_element()`: the node holding
/// the pointer lock, or `0` for none.
pub fn pointer_lock_element() -> u64 {
    dom_slot::<PointerLock>().map_or(0, |slot| slot.element.load(Ordering::Relaxed))
}

/// Record which node holds the pointer lock, as the event layer saw it
/// change.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn set_pointer_lock_element(node: Option<u64>) {
    dom_slot_for_write::<PointerLock>()
        .element
        .store(node.unwrap_or(0), Ordering::Relaxed);
}

// `node.set_pointer_capture(id)` aims every later event of pointer `id` at
// the node until the pointer's last button comes up, whatever is under the
// pointer, the web's `setPointerCapture`. The state follows the web's two
// steps: a call sets the *pending* target, which `has_pointer_capture` reads
// at once; the event driver turns pending into *active* just before it
// delivers that pointer's next event, firing `lostpointercapture` at the old
// target and `gotpointercapture` at the new one. Per app like the bindings,
// so every host and the C ABI share it within one app.
// ---------------------------------------------------------------------------

/// One pointer's capture state.
#[derive(Clone, Copy, Debug)]
struct PointerCapture {
    /// The pointer id.
    id: u64,
    /// A button is held: the only time a capture can be set.
    down: bool,
    /// The node a call asked for (packed handle).
    pending: Option<u64>,
    /// The node events go to now (packed handle).
    active: Option<u64>,
}

/// The app's pointer captures.
#[derive(Default)]
struct Captures {
    list: Mutex<Vec<PointerCapture>>,
    /// Set while any capture is pending or active, so a pointer move with
    /// none skips the lock.
    any: AtomicBool,
}

fn with_captures<R>(f: impl FnOnce(&mut Vec<PointerCapture>) -> R) -> R {
    let slot = dom_slot_for_write::<Captures>();
    let mut guard = slot.list.lock().unwrap_or_else(|e| e.into_inner());
    let r = f(&mut guard);
    guard.retain(|c| c.down || c.pending.is_some() || c.active.is_some());
    slot.any.store(
        guard
            .iter()
            .any(|c| c.pending.is_some() || c.active.is_some()),
        Ordering::Relaxed,
    );
    r
}

/// Whether the app a lookup on this thread reads has any capture pending or
/// active.
fn any_capture() -> bool {
    dom_slot::<Captures>().is_some_and(|slot| slot.any.load(Ordering::Relaxed))
}

fn entry(captures: &mut Vec<PointerCapture>, id: u64) -> &mut PointerCapture {
    if let Some(i) = captures.iter().position(|c| c.id == id) {
        return &mut captures[i];
    }
    captures.push(PointerCapture {
        id,
        down: false,
        pending: None,
        active: None,
    });
    captures.last_mut().expect("just pushed")
}

/// `node.set_pointer_capture(pointer_id)`: aim pointer `pointer_id`'s events
/// at `node` (packed handle) from its next event until its last button comes
/// up. Does nothing, and returns `false`, while the pointer has no button
/// held, as on the web.
pub fn set_pointer_capture(node: u64, pointer_id: u64) -> bool {
    with_captures(|captures| {
        let c = entry(captures, pointer_id);
        if !c.down {
            return false;
        }
        c.pending = Some(node);
        true
    })
}

/// `node.release_pointer_capture(pointer_id)`: give pointer `pointer_id`
/// back to hit testing, when `node` holds it. Another node's capture is
/// left alone.
pub fn release_pointer_capture(node: u64, pointer_id: u64) {
    with_captures(|captures| {
        let c = entry(captures, pointer_id);
        if c.pending == Some(node) {
            c.pending = None;
        }
    });
}

/// `node.has_pointer_capture(pointer_id)`: whether `node` holds pointer
/// `pointer_id`, counting a capture set during this very handler.
pub fn has_pointer_capture(node: u64, pointer_id: u64) -> bool {
    with_captures(|captures| {
        captures
            .iter()
            .any(|c| c.id == pointer_id && c.pending == Some(node))
    })
}

/// Every pointer whose events go to a node now, as `(pointer id, node)`.
/// A page reads this to hand the same capture to the browser.
pub fn active_pointer_captures() -> Vec<(u64, u64)> {
    if !any_capture() {
        return Vec::new();
    }
    with_captures(|captures| {
        captures
            .iter()
            .filter_map(|c| c.active.map(|node| (c.id, node)))
            .collect()
    })
}

/// Whether any pointer is captured or about to be.
pub(crate) fn any_pointer_capture() -> bool {
    any_capture()
}

/// Pointer `id` went down: captures can be set on it from here.
pub(crate) fn pointer_capture_down(id: u64) {
    with_captures(|captures| entry(captures, id).down = true);
}

/// Pointer `id`'s last button came up (or it was cancelled): its capture is
/// released at the next [`take_pointer_capture_change`].
pub(crate) fn pointer_capture_up(id: u64) {
    with_captures(|captures| {
        let c = entry(captures, id);
        c.down = false;
        c.pending = None;
    });
}

/// The node pointer `id`'s events go to now, if one holds it.
pub(crate) fn active_pointer_capture(id: u64) -> Option<u64> {
    if !any_capture() {
        return None;
    }
    with_captures(|captures| captures.iter().find(|c| c.id == id).and_then(|c| c.active))
}

/// Make pointer `id`'s pending capture the active one. Returns the node that
/// lost it and the node that got it, when that changed anything.
pub(crate) fn take_pointer_capture_change(id: u64) -> Option<(Option<u64>, Option<u64>)> {
    if !any_capture() {
        return None;
    }
    with_captures(|captures| {
        let c = captures.iter_mut().find(|c| c.id == id)?;
        if c.pending == c.active {
            return None;
        }
        let lost = c.active;
        c.active = c.pending;
        Some((lost, c.active))
    })
}

/// Drop pointer `id`'s capture outright: the node holding it left the tree.
pub(crate) fn forget_pointer_capture(id: u64) {
    with_captures(|captures| {
        let c = entry(captures, id);
        c.pending = None;
        c.active = None;
    });
}

/// Drop every capture, as a reset does.
pub fn clear_pointer_captures() {
    with_captures(Vec::clear);
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumen_core::node::AppDom;
    use std::sync::Mutex;

    fn record(log: &Arc<Mutex<Vec<String>>>, tag: &'static str) -> Arc<dyn Fn() + Send + Sync> {
        let log = log.clone();
        Arc::new(move || log.lock().unwrap().push(tag.to_string()))
    }

    /// A drag event reads its payload by kind, and only `dragstart` may
    /// write it.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn drag_data_reads_by_kind_and_writes_only_in_dragstart() {
        let _dom = AppDom::default().enter();
        let data = EventData {
            event_type: "dragstart".into(),
            data: lumen_os_dnd::mime::MimePayload::from("card-3"),
            ..Default::default()
        };
        set_current_event(data);
        assert_eq!(event_types(), vec!["text/plain".to_string()]);
        assert_eq!(event_get_data("text"), "card-3");
        assert!(event_set_data("Application/X-Card", "{\"id\":3}"));
        assert_eq!(event_get_data("application/x-card"), "{\"id\":3}");
        assert_eq!(event_types().len(), 2);
        assert_eq!(event_get_data("image/png"), "");

        set_current_event(EventData {
            event_type: "drop".into(),
            ..Default::default()
        });
        assert!(!event_set_data("text/plain", "x"), "a drop cannot write");
        assert!(event_types().is_empty());
        set_current_event(EventData::default());
    }

    #[test]
    fn native_handler_fires_with_event_fields() {
        let _dom = AppDom::default().enter();
        clear_all_bindings();
        let seen = Arc::new(Mutex::new((0u64, String::new())));
        let s = seen.clone();
        let cb: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            *s.lock().unwrap() = (event_target(), event_key());
        });
        register_native_binding(10, "keydown".into(), false, cb);
        let data = EventData {
            event_type: "keydown".into(),
            target: 10,
            key: "Enter".into(),
            ..Default::default()
        };
        dispatch(data, &[], event_bubbles("keydown"), |_| {});
        assert_eq!(*seen.lock().unwrap(), (10, "Enter".to_string()));
        clear_all_bindings();
    }

    /// A handler reads the physical key and the pointer's motion of the
    /// event it runs for.
    #[test]
    fn a_handler_reads_the_key_code_and_the_motion() {
        let _dom = AppDom::default().enter();
        clear_all_bindings();
        let seen = Arc::new(Mutex::new((String::new(), (0.0, 0.0))));
        let s = seen.clone();
        let cb: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            *s.lock().unwrap() = (event_code(), event_movement());
        });
        register_native_binding(11, "pointermove".into(), false, cb);
        let pointer = lumen_core::input::PointerData {
            movement: glam::Vec2::new(3.0, -2.0),
            ..Default::default()
        };
        let data = EventData {
            event_type: "pointermove".into(),
            target: 11,
            code: "KeyW".into(),
            pointer,
            ..Default::default()
        };
        dispatch(data, &[], event_bubbles("pointermove"), |_| {});
        assert_eq!(*seen.lock().unwrap(), ("KeyW".to_string(), (3.0, -2.0)));
        clear_all_bindings();
    }

    /// Asks for the pointer lock queue in order until the input layer takes
    /// them, and the lock's owner reads back as it was recorded.
    #[test]
    fn pointer_lock_asks_queue_and_the_owner_reads_back() {
        let _dom = AppDom::default().enter();
        let _ = take_pointer_lock_asks();
        request_pointer_lock(7);
        exit_pointer_lock();
        assert_eq!(take_pointer_lock_asks(), vec![Some(7), None]);
        assert!(take_pointer_lock_asks().is_empty());
        set_pointer_lock_element(Some(9));
        assert_eq!(pointer_lock_element(), 9);
        set_pointer_lock_element(None);
        assert_eq!(pointer_lock_element(), 0);
    }

    #[test]
    fn capture_then_target_then_bubble_order() {
        let _dom = AppDom::default().enter();
        clear_all_bindings();
        let log = Arc::new(Mutex::new(Vec::new()));
        // Tree: root(1) -> mid(2) -> leaf(3). Bind capture + bubble at each.
        register_native_binding(1, "click".into(), true, record(&log, "root-cap"));
        register_native_binding(1, "click".into(), false, record(&log, "root-bub"));
        register_native_binding(2, "click".into(), true, record(&log, "mid-cap"));
        register_native_binding(2, "click".into(), false, record(&log, "mid-bub"));
        register_native_binding(3, "click".into(), true, record(&log, "leaf-cap"));
        register_native_binding(3, "click".into(), false, record(&log, "leaf-bub"));
        let data = EventData {
            event_type: "click".into(),
            target: 3,
            ..Default::default()
        };
        dispatch(data, &[1, 2], true, |_| {});
        assert_eq!(
            *log.lock().unwrap(),
            vec![
                "root-cap", "mid-cap", // capture down
                "leaf-cap", "leaf-bub", // target (registration order)
                "mid-bub", "root-bub", // bubble up
            ]
        );
        clear_all_bindings();
    }

    #[test]
    fn stop_propagation_halts_after_current_node() {
        let _dom = AppDom::default().enter();
        clear_all_bindings();
        let log = Arc::new(Mutex::new(Vec::new()));
        let l = log.clone();
        register_native_binding(
            2,
            "click".into(),
            false,
            Arc::new(move || {
                l.lock().unwrap().push("mid".to_string());
                event_stop_propagation();
            }),
        );
        register_native_binding(1, "click".into(), false, record(&log, "root"));
        let data = EventData {
            event_type: "click".into(),
            target: 2,
            ..Default::default()
        };
        dispatch(data, &[1], true, |_| {});
        // mid runs, stops propagation; root (bubble) never runs.
        assert_eq!(*log.lock().unwrap(), vec!["mid"]);
        clear_all_bindings();
    }

    #[test]
    fn stop_immediate_halts_remaining_on_same_node() {
        let _dom = AppDom::default().enter();
        clear_all_bindings();
        let log = Arc::new(Mutex::new(Vec::new()));
        let l = log.clone();
        register_native_binding(
            5,
            "click".into(),
            false,
            Arc::new(move || {
                l.lock().unwrap().push("first".to_string());
                event_stop_immediate_propagation();
            }),
        );
        register_native_binding(5, "click".into(), false, record(&log, "second"));
        let data = EventData {
            event_type: "click".into(),
            target: 5,
            ..Default::default()
        };
        dispatch(data, &[], true, |_| {});
        assert_eq!(*log.lock().unwrap(), vec!["first"]);
        clear_all_bindings();
    }

    #[test]
    fn prevent_default_records_on_returned_event() {
        let _dom = AppDom::default().enter();
        clear_all_bindings();
        register_native_binding(7, "click".into(), false, Arc::new(event_prevent_default));
        let data = EventData {
            event_type: "click".into(),
            target: 7,
            ..Default::default()
        };
        let out = dispatch(data, &[], true, |_| {});
        assert!(out.default_prevented);
        clear_all_bindings();
    }

    #[test]
    fn unbind_stops_delivery() {
        let _dom = AppDom::default().enter();
        clear_all_bindings();
        let log = Arc::new(Mutex::new(Vec::new()));
        let tok = register_native_binding(9, "click".into(), false, record(&log, "hit"));
        assert!(unregister_binding(tok).is_some());
        let data = EventData {
            event_type: "click".into(),
            target: 9,
            ..Default::default()
        };
        dispatch(data, &[], true, |_| {});
        assert!(log.lock().unwrap().is_empty());
        clear_all_bindings();
    }

    #[test]
    fn non_bubbling_event_skips_ancestors() {
        let _dom = AppDom::default().enter();
        clear_all_bindings();
        let log = Arc::new(Mutex::new(Vec::new()));
        register_native_binding(1, "focus".into(), false, record(&log, "root-bub"));
        register_native_binding(2, "focus".into(), false, record(&log, "target"));
        let data = EventData {
            event_type: "focus".into(),
            target: 2,
            ..Default::default()
        };
        dispatch(data, &[1], event_bubbles("focus"), |_| {});
        // focus does not bubble: only the target handler runs.
        assert_eq!(*log.lock().unwrap(), vec!["target"]);
        clear_all_bindings();
    }
}
