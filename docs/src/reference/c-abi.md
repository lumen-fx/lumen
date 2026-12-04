# C ABI

Every function, type and constant the `lumen` library exports to C. The
[Python](../guides/python.md) and [C++](../guides/cpp.md) SDKs wrap this
surface; read their guides to write an app, and this page when you call the
library directly or need the exact contract behind an SDK call.

## Headers and library

Two headers describe the ABI, both in the repository's `include/` directory:

- `include/lumen.h` is the header you include. It defines the status enum,
  the tagged `LumenValue`, the `LumenEvent` struct and the callback types.
- `include/lumen_simple.h` is generated from the Rust source and included by
  `lumen.h`. It declares the handle types and most entry points.

Build the library from a checkout:

```sh
cargo build -p lumen
cargo build -p lumen --release
```

The build writes the shared library (`liblumen.so`, `liblumen.dylib` or
`lumen.dll`) to `target/debug` or `target/release`. An installed toolchain
carries the same library beside `lumenc`. The build also renders a `lumen.pc`
file into the crate's output directory; install it where pkg-config looks and
`pkg-config --cflags --libs lumen` gives the include path and `-llumen`.

## Conventions

### Status codes

Every function returns `LumenStatus`, except the constructors, which return
`NULL` on failure, and the few functions whose result is a handle, a token or
a pointer.

| Constant | Value | Meaning |
| --- | --- | --- |
| `LUMEN_OK` | 0 | Success. |
| `LUMEN_ERR_BAD_PATH` | 1 | App directory missing or unusable. |
| `LUMEN_ERR_BAD_ARG` | 2 | Null, non-UTF-8, or out-of-range argument; also a signal of another type, or an unknown function. |
| `LUMEN_ERR_RUNTIME` | 3 | Runtime failure. |
| `LUMEN_ERR_INTERNAL` | 4 | Internal failure. |
| `LUMEN_ERR_PARSE` | 5 | Markup parse failure. |
| `LUMEN_ERR_CSS` | 6 | CSS or selector parse failure. |
| `LUMEN_ERR_ASSET` | 7 | Asset load failure. |
| `LUMEN_ERR_WINDOW` | 8 | Windowing failure. |
| `LUMEN_ERR_SCRIPT` | 9 | Script failure. |
| `LUMEN_ERR_IO` | 10 | I/O failure. |
| `LUMEN_ERR_INVALID_HANDLE` | 11 | Handle does not resolve. |
| `LUMEN_ERR_INVALID_VALUE` | 12 | Value could not be converted. |
| `LUMEN_ERR_PANIC` | 13 | A Rust panic was caught at the boundary. |
| `LUMEN_ERR_BUFFER_TOO_SMALL` | 14 | Output buffer too small; `*out_len` holds the required capacity. |

No Rust panic crosses the boundary: one is caught and returned as
`LUMEN_ERR_PANIC`.

### Errors

| Function | Behaviour |
| --- | --- |
| `const char *lumen_last_error(void)` | The message of the last failing call on this thread. When this thread recorded none, the most recent message from any thread. `NULL` when no error was ever recorded. |
| `const char *lumen_last_error_global(void)` | The most recent message from any thread, without the thread-local lookup. |
| `const char *lumen_status_message(LumenStatus status)` | A static description of a status code. Do not free it. |

The pointers from `lumen_last_error` and `lumen_last_error_global` stay valid
until the next `lumen_*` call that records an error.

### Strings out

Functions that copy a string into your buffer take `(char *buf, size_t
buf_len, size_t *out_len)`. On success the bytes are written with a trailing
NUL and `*out_len` is the length without it. When `buf` is `NULL` or too
small, nothing is written, `*out_len` is set to the capacity needed (the NUL
included), and the call returns `LUMEN_ERR_BUFFER_TOO_SMALL`. Call once to
size the buffer, then again to fill it.

### Owned buffers

What Lumen allocates for you is yours to release, each with its own function:

| Type | Returned by | Release with |
| --- | --- | --- |
| `LumenNodeList` | `lumen_query`, `lumen_node_children` | `lumen_nodelist_free` |
| `LumenKVList` | `lumen_node_computed_style`, `lumen_node_attrs`, `lumen_node_inline_style`, `lumen_node_component`, `lumen_signals_all` | `lumen_kvlist_free` |
| `LumenStrList` | `lumen_node_classes`, `lumen_node_components`, `lumen_event_types` | `lumen_strlist_free` |
| `char *` | `lumen_node_outer_markup`, `lumen_node_inner_markup`, `lumen_dump_tree` | `lumen_string_free` |
| `LumenValue` | `lumen_call`, `lumen_signal_get_array`, `lumen_event_detail` | `lumen_value_free` |

Release each once. Never pass `lumen_value_free` a value you built yourself.

Pointers Lumen passes into a callback are borrowed for the call; copy what you
keep. Pointers you pass in are copied before the call returns, so you may
free them at once.

### Callbacks and `user_data`

Every callback is registered with an opaque `user_data` pointer that Lumen
stores and hands back unchanged. Lumen never dereferences it. Keeping the
referent alive and safe to read from the tick thread is up to you.

How long it must live depends on who decides the callback's lifetime:

- Callbacks tied to the app (`lumen_app_expose`, `lumen_app_on_ready`,
  `lumen_app_on_close`) need their `user_data` until `lumen_app_run` or
  `lumen_app_run_headless` returns.
- Callbacks whose lifetime Lumen decides (`lumen_on`, `lumen_signal_watch`,
  `lumen_window_set_timeout`, `lumen_window_set_interval`) take a
  `LumenFreeFn` as well. Lumen calls it with the same `user_data` exactly
  once, after the last call of the callback has returned: when it is unbound,
  when a timeout has fired, when a timer is cleared, or at once when the
  registration fails. It never runs while the callback runs, so a callback
  that unbinds itself is safe. It runs on whichever thread drops the last
  reference. Pass `NULL` when there is nothing to release.

```c
typedef void (*LumenFreeFn)(void *user_data);
```

### Threading

Every `lumen_*` function is safe to call from any thread. Callbacks run on
the app's tick thread, which is generally not the thread that called
`lumen_app_run`. Guard shared state they touch, and return quickly: a slow
callback stalls rendering, input and timers until it returns.

### The per-tick snapshot

Reads (queries, traversal, introspection, signal getters) see the app as of
the last finished tick, with the DOM edits queued since replayed over it:
after `lumen_node_append`, `lumen_node_children` includes the child, and a
handle to a removed element reads as invalid at once. Values a restyle or a
layout derives (computed style, geometry) update on the next tick. Writes (DOM
edits, signal sets, navigation) apply on the next tick, which is also when
they show on screen.

The snapshot belongs to the app the calling thread ticks: inside a callback,
the app that fired it; after `lumen_app_run_headless` returns, the app it
ran. Any other thread reads the process's only app, and an empty tree while
several apps run in one process. Event listeners, pointer capture and the
pointer lock belong to an app the same way: a listener added on a thread that
ticks no app, while several apps run, reaches none of them.

### ABI version

`LUMEN_API_VERSION` in `lumen.h` is the header's version, packed as `(major
<< 16) | (minor << 8) | patch`, with `LUMEN_API_VERSION_MAJOR`, `_MINOR` and
`_PATCH` beside it. `lumen_abi_version()` returns the loaded library's
version in the same packing. Compare the two at startup and refuse a
mismatch in the major-minor pair. This page describes ABI 0.21.

## Lifecycle

| Function | Behaviour |
| --- | --- |
| `LumenApp *lumen_app_new(const char *dir)` | Build an app rooted at `dir`, which must exist and contain `lumen.toml`, `src/main.lmn`, or both. The markup is parsed from source. Returns `NULL` on error. |
| `LumenApp *lumen_app_new_from_lmna(const uint8_t *data, size_t len, const char *base_dir)` | Build an app from compiled artifact bytes, with no parser. The bytes are copied at once. `base_dir` is what relative asset paths resolve against; `NULL` means the working directory. The bytes are checked when the app runs. |
| `const char *lumen_artifact_format(void)` | The compiled-app format this library reads, as the text `lumen-artifact-format <N>`. Compare it before handing `lumen_app_new_from_lmna` artifact bytes. Do not free it. |
| `LumenStatus lumen_app_set_title(LumenApp *app, const char *title)` | Override the window title. |
| `LumenStatus lumen_app_set_size(LumenApp *app, uint32_t w, uint32_t h)` | Override the initial window size, in logical pixels. |
| `LumenStatus lumen_app_expose(LumenApp *app, const char *name, uint32_t arg_count, LumenFn func, void *user_data)` | Expose a native function to the app's scripts; see [Exposed functions](#exposed-functions). |
| `LumenStatus lumen_app_on_ready(LumenApp *app, LumenReadyFn cb, void *user_data)` | Call `cb` once, on the first tick the element tree can be queried and before any input is handled. Lookups resolve inside it, and listeners bound there hear the first click. Several hooks run in registration order. |
| `LumenStatus lumen_app_on_close(LumenApp *app, LumenCloseFn cb, void *user_data)` | Call `cb` when a window is asked to close, before anything is torn down; see [Closing](#closing). A second registration replaces the first. |
| `LumenStatus lumen_app_run(LumenApp *app)` | Consume the handle and run the app until it ends. Blocks; the handle is freed on return. |
| `LumenStatus lumen_app_run_headless(LumenApp *app, uint32_t ticks)` | Consume the handle and run `ticks` ticks with no window, no GPU surface and nothing rendered. Scripts, bindings, `<for>` and `<if>` reconciliation, ready hooks, timers and signal watchers all run; no input arrives, so pointer and key listeners do not fire. `ticks = 0` builds and drops the app, which checks that it loads. |
| `void lumen_app_free(LumenApp *app)` | Drop a handle without running it. Safe on `NULL`. Never call it after `lumen_app_run` or `lumen_app_run_headless`. |
| `LumenStatus lumen_app_quit(void)` | Ask the running app to quit. Every window is asked to close, and a close hook's veto cancels the quit. Takes no `LumenApp`, which the run consumed. |
| `uint32_t lumen_abi_version(void)` | The library's packed ABI version. |

Register hooks and exposed functions before `lumen_app_run`.

```c
typedef void (*LumenReadyFn)(void *user_data);
```

### The headless handoff

When the process carries `LUMEN_HEADLESS` (any value), `lumen_app_run`
opens no window: it renders offscreen, the way `lumenc run --headless` runs a
markup app. `LUMEN_HEADLESS_TICKS` bounds the run to that many ticks,
`LUMEN_HEADLESS_DPR` sets the device pixel ratio, and `LUMEN_HEADLESS_SIZE`
(`WxH`) the viewport. Without a tick bound the run lasts until the app quits
or the process gets SIGINT or SIGTERM. A malformed value makes
`lumen_app_run` return `LUMEN_ERR_BAD_ARG` instead of opening a window.

### Closing

```c
typedef int (*LumenCloseFn)(void *user_data);
```

The close hook fires once per close request: the window's close button, the
first SIGINT or SIGTERM on Unix, `lumen_window_close`, or `lumen_app_quit`.
Return non-zero to let the window close, `0` to keep it open; the hook fires
again on the next request. A script's `on_close` can veto as well, and either
veto keeps the window. On Unix a second SIGINT or SIGTERM bypasses the hook
and exits. Under `lumen_app_run_headless` the hook fires for
`lumen_window_close` and `lumen_app_quit` only.

### Crash handling

`lumen_app_run` installs [crash handling](../guides/packaging.md#when-the-app-crashes)
before the window opens, unless `[crash] enabled = false`; the headless runs
do not. The `lumen-crash` helper is looked for beside the host's executable,
then beside the Lumen library. Crash handling takes the process's panic hook
and its fault handlers (signal handlers on Linux, the task's exception ports
on macOS, the unhandled-exception filter on Windows) for the rest of the
process's life; a host that installs its own after `lumen_app_run` started
replaces that part of it.

## Values

`LumenValue` is a tagged union: a `LumenKind` and a payload in `as_`.

| `LumenKind` | Payload field | Type |
| --- | --- | --- |
| `LUMEN_NIL` | | none |
| `LUMEN_BOOL` | `as_.boolean` | `int`, `0` is false |
| `LUMEN_INT` | `as_.integer` | `int64_t` |
| `LUMEN_FLOAT` | `as_.float_` | `double` |
| `LUMEN_STRING` | `as_.string` | `const char *`, UTF-8, NUL-terminated |
| `LUMEN_ARRAY` | `as_.array` | `LumenArrayView { const LumenValue *items; size_t len; }` |
| `LUMEN_MAP` | `as_.map` | `LumenMapView { const LumenMapEntry *entries; size_t len; }` |

`LumenMapEntry` is `{ const char *key; LumenValue value; }`. Both views are
borrowed from whoever built the value.

## Exposed functions

```c
typedef void (*LumenFn)(LumenValue *out, int argc, const LumenValue *argv, void *user_data);
```

`lumen_app_expose(app, name, arg_count, func, user_data)` registers `func`
into every script host the app runs, under the `native` namespace. A candela
script calls it as `native::name(...)`:

```rust
host "native" {
    fn now_ms(...) -> any;
}

fn on_start() {
    let t = native::now_ms();
}
```

A script run from source finds the function without the `host` block; a
script compiled ahead of time sees only its own text and needs the block. See
[candela scripting](scripting-candela.md#native-functions-from-the-embedder).
Rhai and Lua scripts call it as a global function, `now_ms()`; Rhai checks
`arg_count`, Lua does not.

`func` writes its result through `out`, which is never `NULL` and starts as
`LUMEN_NIL`, so a function with nothing to return leaves it alone. The
out-parameter keeps the callback expressible from bindings that cannot form an
aggregate return, such as ctypes and libffi. Lumen reads `*out` after `func`
returns, so pointers the result carries must outlive the call: static or heap
storage works, a local buffer does not.

Scalars and strings arrive in full. Array and map arguments arrive as
`LUMEN_NIL`. The result may be any kind, arrays and maps included.

## Script calls

| Function | Behaviour |
| --- | --- |
| `LumenStatus lumen_call(const char *ns, const char *name, uint32_t argc, const LumenValue *argv, LumenValue *out)` | Call the script function `name` in namespace `ns`. `ns` is what a script writes (`"canvas"` for `canvas::fill_rect`); `NULL`, `""` or `"lumen"` is the runtime's own and `"native"` the embedder's. The result goes into `*out`, which you release with `lumen_value_free`; pass `NULL` to drop it. |
| `void lumen_value_free(LumenValue *value)` | Release a value Lumen wrote, all the way down. `*value` reads as `LUMEN_NIL` afterwards. |

```c
LumenValue args[5] = {
    {LUMEN_STRING, {.string = "art"}},
    {LUMEN_FLOAT, {.float_ = 0}}, {LUMEN_FLOAT, {.float_ = 0}},
    {LUMEN_FLOAT, {.float_ = 16}}, {LUMEN_FLOAT, {.float_ = 16}},
};
LumenValue out;
if (lumen_call("canvas", "fill_rect", 5, args, &out) == LUMEN_OK)
    lumen_value_free(&out);
```

The arguments are borrowed for the call and checked against the function's
signature the way a script's call is. An unknown function or arguments that
do not fit return `LUMEN_ERR_BAD_ARG`; a function that reports a failure
returns `LUMEN_ERR_SCRIPT`. `lumen_last_error` says which. Arrays and maps
cross in full in both directions.

`lumen_call` works from any thread once the app is built: from a callback,
from another thread while `lumen_app_run` blocks, or after
`lumen_app_run_headless` returns. Commands the function issues apply on the
next tick. A module's functions are there when the app declares the module
under `[dependencies]`.

## Signals

### Scalar signals

One typed family, a set/get pair per type, keyed by signal name:

| Function | Behaviour |
| --- | --- |
| `lumen_signal_set_str(const char *name, const char *value)` | Store a string. `NULL` stores an empty string. |
| `lumen_signal_get_str(const char *name, char *buf, size_t buf_len, size_t *out_len)` | Read a string, string-out convention. |
| `lumen_signal_set_int64(const char *name, int64_t value)` / `lumen_signal_get_int64(const char *name, int64_t *out)` | A 64-bit integer. |
| `lumen_signal_set_float64(const char *name, double value)` / `lumen_signal_get_float64(const char *name, double *out)` | A double. |
| `lumen_signal_set_bool(const char *name, bool value)` / `lumen_signal_get_bool(const char *name, bool *out)` | A boolean. |
| `lumen_signal_set_color(const char *name, const uint8_t *rgba)` / `lumen_signal_get_color(const char *name, uint8_t *out)` | Four bytes, R, G, B, A, each `0` to `255`. |
| `lumen_signal_clear(const char *name)` | Clear a signal: a scalar to the empty string, an array to no rows. |

A setter's value reads back at once and reaches markup on the next tick. A
getter reads what was written last, by you or by the running app (a script, a
two-way binding), as of the last finished tick. A getter returns
`LUMEN_ERR_BAD_ARG` when the signal holds no value of that type. Markup bound
with `bind-text` shows any of these: numbers as decimals, booleans as `true`
or `false`.

### Array signals

An array signal is the list a `<for each="$name">` renders, one map per row.

| Function | Behaviour |
| --- | --- |
| `lumen_signal_set_array(const char *name, const LumenValue *value)` | Replace the rows. `value->kind` must be `LUMEN_ARRAY`, each item a `LUMEN_MAP` whose entries become one row. Values are stored as text. |
| `lumen_signal_get_array(const char *name, LumenValue *out)` | Read the rows into `*out`: a `LUMEN_ARRAY` of `LUMEN_MAP` rows with `LUMEN_STRING` fields, the shape `lumen_signal_set_array` takes. Release it with `lumen_value_free`. `LUMEN_ERR_BAD_ARG` when no array signal has the name. |
| `lumen_signals_all(LumenKVList *out)` | Every scalar signal as name and text. Release with `lumen_kvlist_free`. |

### Watching

```c
typedef void (*LumenWatchFn)(const char *name, const LumenValue *value, void *user_data);
```

| Function | Behaviour |
| --- | --- |
| `LumenWatchToken lumen_signal_watch(const char *name, LumenWatchFn cb, void *user_data, LumenFreeFn free)` | Call `cb` on the tick thread once per tick in which the signal's value changed, and once on the first tick it sees a value, so a new watcher learns the current state. Returns a token, or `0` when `cb` or `name` is `NULL` or `name` is not UTF-8. |
| `LumenStatus lumen_signal_unwatch(LumenWatchToken token)` | Stop the watcher. Its `free` runs once no call is in flight. A no-op for an unknown token; safe from inside the watcher. |

A watch is global, independent of any `LumenApp`, and can be registered
before the app is built. Several watchers on one name all fire. It fires only
while the app runs. `value` is borrowed for the call and has the kind of the
stored value: `LUMEN_BOOL`, `LUMEN_INT`, `LUMEN_FLOAT`, `LUMEN_STRING`, a
color as `LUMEN_INT` packed `0xRRGGBBAA`, and an array signal as a
`LUMEN_ARRAY` of `LUMEN_MAP` rows. Other stored kinds arrive as `LUMEN_NIL`.

## Timers

The web's `setTimeout` and `setInterval`.

```c
typedef void (*LumenTimerFn)(void *user_data);
```

| Function | Behaviour |
| --- | --- |
| `LumenTimer lumen_window_set_timeout(double seconds, LumenTimerFn cb, void *user_data, LumenFreeFn free)` | Call `cb` once, `seconds` from now. `0` fires on the next tick. |
| `LumenTimer lumen_window_set_interval(double seconds, LumenTimerFn cb, void *user_data, LumenFreeFn free)` | Call `cb` every `seconds` until cleared. `0` fires on every tick. |
| `LumenStatus lumen_window_clear_timer(LumenTimer timer)` | Cancel a timer. A no-op for one that already fired, was cleared, or is `0`. Safe from any thread and from the timer's own callback. |

Both setters return the timer, or `0` for a `NULL` callback or a delay that
is negative or not finite. `free` runs once a timeout has fired or a timer is
cleared. Timers can be set before the app runs, and fire on the tick thread.

## Navigation, window and history

### Pages and history

| Function | Behaviour |
| --- | --- |
| `lumen_window_set_href(const char *path)` | Go to a page path (`"settings"`, `"/user/7"`, `"/"`), resolved by the longest existing page prefix, not as a URL. |
| `lumen_window_reload(void)` | Load the current page again. |
| `lumen_window_location_path(char *buf, size_t buf_len, size_t *out_len)` | The current page path, string-out convention. Empty before the first page mounts; it lags a navigation by at most one tick. |
| `lumen_history_back(void)` | One entry back. A no-op at the start. |
| `lumen_history_forward(void)` | One entry forward. A no-op at the end. |
| `lumen_history_go(int delta)` | Move `delta` entries; negative goes back. |

### The window

`LumenWindow` is a window handle, a `uint64_t`. `LUMEN_WINDOW_CURRENT` (`0`)
names the window of the event being handled, else the app's main window. A
handle that names no window returns `LUMEN_ERR_INVALID_HANDLE`.

The setters ask for a change, which the window takes after the tick; the
getters report what the window has, so a new title or size reads back on a
later tick. The window manager may refuse or adjust a size.

| Function | Behaviour |
| --- | --- |
| `lumen_window_set_title(LumenWindow window, const char *title)` | Ask for a new title. |
| `lumen_window_title(LumenWindow window, char *buf, size_t buf_len, size_t *out_len)` | The title the window has, string-out convention. |
| `lumen_window_set_size(LumenWindow window, float width, float height)` | Ask for a new inner size in logical pixels. A maximized window is restored first. A side that is not a positive finite number returns `LUMEN_ERR_BAD_ARG`. |
| `lumen_window_size(LumenWindow window, float *width, float *height)` | The inner size the window has, in logical pixels. |
| `lumen_window_dpr(LumenWindow window, float *out)` | The window's device pixel ratio. |
| `lumen_window_close(LumenWindow window)` | Close the window through the close hook, which can keep it open. Closing the main window ends the app unless `[app] quit = "explicit"`. |

## The DOM

`LumenNode` is an opaque `uint64_t` element handle; `0` means no element.

### Query and traverse

| Function | Behaviour |
| --- | --- |
| `lumen_document(LumenNode *out)` | The document root, or `0` before the first tick. |
| `lumen_get_by_id(const char *id, LumenNode *out)` | The element with that `id`, or `0`. |
| `lumen_query(const char *selector, LumenNodeList *out_list)` | Every element matching a CSS selector, in document order. A bad selector returns `LUMEN_ERR_CSS`. |
| `lumen_query_len(const char *selector, size_t *out_len)` | The number of matches. |
| `lumen_query_single(const char *selector, LumenNode *out)` | The match when there is exactly one; any other count returns `LUMEN_ERR_BAD_ARG` and writes `0`. |
| `lumen_node_parent(LumenNode node, LumenNode *out)` | The parent, or `0`. |
| `lumen_node_first_child` / `lumen_node_last_child` / `lumen_node_next` / `lumen_node_prev` | `(LumenNode node, LumenNode *out)`: the first child, last child, next and previous sibling, or `0`. |
| `lumen_node_children(LumenNode node, LumenNodeList *out_list)` | The children in document order. |
| `lumen_node_closest(LumenNode node, const char *selector, LumenNode *out)` | The nearest ancestor-or-self matching the selector, or `0`. |
| `lumen_node_valid(LumenNode node, int *out)` | `1` when the handle names an element in the tree, one created this tick included, else `0`. |
| `lumen_nodelist_get(LumenNodeList list, size_t index, LumenNode *out)` | One handle from a list; walk `0` to `list.len`. Out of range returns `LUMEN_ERR_BAD_ARG`. |
| `void lumen_nodelist_free(LumenNodeList list)` | Release a list. |

`LumenNodeList` is `{ LumenNode *ptr; size_t len; }`.

### Mutate

| Function | Behaviour |
| --- | --- |
| `lumen_document_create(const char *tag, LumenNode *out)` | A new detached element. The handle is usable at once; the element shows once attached, on the tick the edits apply. |
| `lumen_node_clone(LumenNode source, LumenNode *out)` | A detached deep copy of a subtree. |
| `lumen_node_set_attr(LumenNode node, const char *name, const char *value)` | Set an attribute. `id`, `class`, `text` and `disabled` set their typed state; any other name lands in the attribute map. |
| `lumen_node_remove_attr(LumenNode node, const char *name)` | Remove an attribute. |
| `lumen_node_set_text(LumenNode node, const char *text)` | Replace the text content. |
| `lumen_node_set_inner_markup(LumenNode node, const char *markup)` | Replace the children with the elements a markup fragment describes. Never pass it untrusted text: it builds live elements. Does nothing in an app built with `lumen_app_new_from_lmna`, which has no parser. |
| `lumen_node_class_add` / `lumen_node_class_remove` / `lumen_node_class_toggle` | `(LumenNode node, const char *class_)`: edit the class list. |
| `lumen_node_set_style(LumenNode node, const char *name, const char *value)` | Set one inline style property. |
| `lumen_node_remove_style(LumenNode node, const char *name)` | Remove one inline style property. |
| `lumen_node_append(LumenNode parent, LumenNode child)` | Append `child` under `parent`. |
| `lumen_node_insert_before(LumenNode parent, LumenNode child, LumenNode reference)` | Insert before `reference`; `0` appends. |
| `lumen_node_set_parent(LumenNode node, LumenNode parent)` | Move `node` under `parent`. |
| `lumen_node_replace_with(LumenNode old, LumenNode new_)` | Put `new_` where `old` is and remove `old`'s subtree. |
| `lumen_node_remove(LumenNode node)` | Remove the element and its subtree. |

### Introspection

| Function | Behaviour |
| --- | --- |
| `lumen_node_rect(LumenNode node, LumenRect *out)` | The laid-out border box. `LumenRect` carries `x`, `y` (relative to the parent), `width`, `height`, and `client_x`, `client_y` (window coordinates). |
| `lumen_node_content_rect(LumenNode node, LumenRect *out)` | The content box, padding and border removed. |
| `lumen_node_scroll(LumenNode node, LumenScroll *out)` | Scroll offsets `x`, `y` and their limits `max_x`, `max_y`. |
| `lumen_node_is_visible(LumenNode node, int *out)` | Effective visibility. |
| `lumen_node_z_index(LumenNode node, int *out)` | Resolved stacking order. |
| `lumen_node_entity_id(LumenNode node, uint32_t *out_index, uint32_t *out_gen)` | The entity index and generation. |
| `lumen_node_computed_style(LumenNode node, LumenKVList *out)` | Every style property after the cascade. |
| `lumen_node_attrs(LumenNode node, LumenKVList *out)` | The attribute map. |
| `lumen_node_inline_style(LumenNode node, LumenKVList *out)` | The inline style properties. |
| `lumen_node_component(LumenNode node, const char *name, LumenKVList *out)` | The fields of one component. A name outside the set below returns `LUMEN_ERR_BAD_ARG`. |
| `lumen_node_classes(LumenNode node, LumenStrList *out)` | The class list. |
| `lumen_node_components(LumenNode node, LumenStrList *out)` | The names of the components below that the element carries. |
| `lumen_node_outer_markup(LumenNode node, char **out)` | The subtree as markup text. |
| `lumen_node_inner_markup(LumenNode node, char **out)` | The children as markup text. |
| `lumen_dump_tree(char **out)` | The whole tree as text. |
| `lumen_pointer_state(LumenPointerState *out)` | Pointer `x`, `y`, `inside`, `buttons`, and the `shift`, `ctrl`, `alt`, `super_` flags. |
| `lumen_frame_info(LumenFrameInfo *out)` | `frame` (the tick counter), `dt_ms` and `dirty_count` (elements awaiting layout). |
| `void lumen_kvlist_free(LumenKVList list)` / `void lumen_strlist_free(LumenStrList list)` / `void lumen_string_free(char *s)` | Release what the reads above return. |

`LumenKVList` is `{ LumenKV *ptr; size_t len; }` with `LumenKV { char *key;
char *value; }`; `LumenStrList` is `{ char **ptr; size_t len; }`.

The components `lumen_node_component` reads are `LayoutBox`, `Visuals`,
`Opacity`, `ZIndex`, `Visible`, `TextContent`, `LumenClasses`,
`LumenAttributes`, `InlineStyle` and `Style`.

### Pointer capture and lock

| Function | Behaviour |
| --- | --- |
| `lumen_node_set_pointer_capture(LumenNode node, uint64_t pointer_id)` | Send that pointer's events to `node` until its last button comes up. Takes effect at the pointer's next event; does nothing while no button is held. |
| `lumen_node_release_pointer_capture(LumenNode node, uint64_t pointer_id)` | Give the pointer back to hit testing, when `node` holds it. |
| `lumen_node_has_pointer_capture(LumenNode node, uint64_t pointer_id, int *out)` | Whether `node` holds the pointer, a capture set during the running handler included. |
| `lumen_node_request_pointer_lock(LumenNode node)` | Ask for the pointer lock on `node`: the cursor hides and stays put, and moves carry the motion. Granted only to the focused element during or just after a key or button press; `pointerlockchange` or `pointerlockerror` on `node` answers. |
| `lumen_exit_pointer_lock(void)` | End the pointer lock, whoever holds it. |
| `LumenNode lumen_pointer_lock_element(void)` | The element holding the lock, or `0`. |

## Events

```c
typedef void (*LumenEventFn)(const LumenEvent *event, void *user_data);
```

| Function | Behaviour |
| --- | --- |
| `LumenEventToken lumen_on(LumenNode node, const char *event_type, int capture, LumenEventFn callback, void *user_data, LumenFreeFn free)` | Call `callback` for every `event_type` event that reaches `node`. A non-zero `capture` hears it on the way down rather than on the way up. Returns a token, or `0` on a bad argument. |
| `LumenStatus lumen_off(LumenEventToken token)` | Unbind. A no-op for an unknown token; safe from inside the listener. |

Events travel capture, then target, then bubble, as in a browser. Bind a
`click` on a button to handle that button's clicks; a listener on an ancestor
hears its descendants' events as they bubble.

### Event names

The runtime raises:

- `click`, `dblclick`, `contextmenu`
- `pointerdown`, `pointerup`, `pointermove`, `pointercancel`, `pointerenter`,
  `pointerleave`, `gotpointercapture`, `lostpointercapture`
- `pointerlockchange`, `pointerlockerror`
- `wheel`
- `keydown`, `keyup`
- `input`, `change`, `submit`
- `focus`, `blur`
- `scroll`
- `rangechange`, on a virtualized `<for>` when the items it has mounted
  change
- `beforetoggle`, `toggle`, on a popover when it opens or closes
- `dragstart`, `dragenter`, `dragover`, `dragleave`, `drop`, `dragend`

`scroll`, `rangechange`, `beforetoggle` and `toggle` do not bubble. `keydown`
and `keyup` go to the focused element, or to the document root when nothing
has focus, so a listener on the root hears app-wide keys. A module raises
events of its own under its own names, such as a dock's `layoutchange`; bind
them with `lumen_on` like a built-in event and read what they carry with
`lumen_event_detail`.

`click` (link navigation) and `contextmenu` have a default action that
`lumen_event_prevent_default` cancels; on a `dragstart` it cancels the drag,
and on a module's cancelable event it tells the module not to go ahead. A
file dropped from another application is a `drop` carrying `text/uri-list`.

### `LumenEvent`

The callback receives the event's scalar fields, borrowed for the call:

| Field | Meaning |
| --- | --- |
| `target`, `current_target` | The innermost element the event is about, and the element whose listener runs. |
| `local_x`, `local_y` | The pointer relative to the target's painted box, scrolling included. |
| `client_x`, `client_y` | The pointer in window coordinates. |
| `delta_x`, `delta_y` | A wheel's movement, in pixels. |
| `delta_mode` | The unit the wheel reported in: `LUMEN_DELTA_PIXEL` (a touchpad), `LUMEN_DELTA_LINE` (a notched wheel), `LUMEN_DELTA_PAGE`. |
| `button` | The web button code: `0` primary, `1` middle, `2` secondary, `3` back, `4` forward, `5` pen eraser, `-1` none. |
| `buttons` | A mask of held buttons: `1` primary, `2` secondary, `4` middle, `8` back, `16` forward, `32` eraser. |
| `shift`, `ctrl`, `alt`, `super_` | Modifier flags, `0` or `1`. |
| `pointer_id` | The pointer; the mouse is `1`. |
| `pointer_type` | `LUMEN_POINTER_MOUSE`, `LUMEN_POINTER_PEN` or `LUMEN_POINTER_TOUCH`. |
| `is_primary` | Whether this is the primary pointer of its type. |
| `pressure`, `tangential_pressure` | `0` to `1`, and `-1` to `1`. |
| `tilt_x`, `tilt_y`, `twist` | Pen angles in degrees. |
| `width`, `height` | The contact size in logical pixels. |
| `movement_x`, `movement_y` | How far the pointer moved since its previous move; the device's motion under a pointer lock. |

### Inside a listener

These read and act on the event being dispatched. They work only inside a
`LumenEventFn`, on the thread that runs it.

| Function | Behaviour |
| --- | --- |
| `lumen_event_type(char *buf, size_t buf_len, size_t *out_len)` | The event name. |
| `lumen_event_key(...)` | A key event's `key`, the character or key name. |
| `lumen_event_code(...)` | A key event's `code`, where the key sits by its DOM name (`KeyW`, `ShiftLeft`), the same on every layout. |
| `lumen_event_value(...)` | An `input` or `change` event's value. |
| `LumenNode lumen_event_target(void)` / `LumenNode lumen_event_current_target(void)` | The handles, `0` outside a listener. |
| `lumen_event_detail(LumenValue *out)` | What the event carries, as a map: a module's event detail, a `rangechange`'s `first` and `last` item indices, a popover `toggle`'s `old_state` and `new_state`; an empty map for other events. Release with `lumen_value_free`. |
| `lumen_event_types(LumenStrList *out)` | The MIME types a drag event carries, in the order they were set; an empty list for other events. |
| `lumen_event_data(const char *kind, char *buf, size_t buf_len, size_t *out_len)` | What a drag event carries under a MIME type, as text; empty when it carries none. `"text"` and `"url"` stand for `text/plain` and `text/uri-list`. |
| `lumen_event_set_data(const char *kind, const char *value)` | From a `dragstart` listener, put a value in the drag under a MIME type. `LUMEN_ERR_BAD_ARG` from any other listener. |
| `lumen_event_prevent_default(void)` | Cancel the default action. |
| `lumen_event_stop_propagation(void)` | Stop the event reaching further elements. |
| `lumen_event_stop_immediate_propagation(void)` | Stop the event reaching any further listener, on this element or another. |

The four string readers take the [string-out](#strings-out) arguments.
