# candela scripting reference

Every builtin the candela script host registers, with its signature, parameters,
and behaviour. candela is Lumen's default script language; for the task-oriented
introduction see [Scripting](../guides/scripting.md). The candela language itself
is documented separately at [/candela/](https://docs.lumenfx.dev/candela/); this
page covers only the Lumen surface.

The same surface in the other hosts, under the same names:
[rhai](scripting-rhai.md), [lua](scripting-lua.md). One structural difference
shapes those names: a candela host function is keyed by name alone and cannot
be overloaded on arity, so a call with two forms gets two names on every host:
`page(path)` and `page_current()`, `computed_style(prop)` and
`computed_style_all()`.

## Selecting the host

Each script file picks its host from its own extension: `.cdl` runs under
candela, `.lua` under Lua, `.rhai` under Rhai. Files of one language combine
into a single program; an app that ships two languages runs both hosts, sharing
signals but not functions.

An inline `<script>` block has no extension. It joins the app's one external
language when there is exactly one, and candela otherwise.

`lumen.toml` overrides all of it and puts every script on one engine:

```toml
[script]
engine = "candela"
```

## Reaching the builtins

candela resolves host functions through a typed `host "lumen" { ... }` block. One
import line declares the whole Lumen surface:

```rust
import "lumen.cdl";

fn on_start() {
    lumen::signal_set("greeting", "hi");
}

fn main() {}
```

The import is replaced with the declarations before compilation, so no
`lumen.cdl` file is read from disk. Without the import (or a hand-written `host`
block), the source still compiles, and calling a builtin fails at run time:

```text
lumen::signal_set: the `lumen` builtins are not declared here; add `import "lumen.cdl";`
```

A call to a name the namespace does not have reads differently. The import is in
place; the function is not on the surface, and where the same name lives in a
namespace the app can reach, the message names it:

```text
the `lumen` namespace has no `read_file` (called as `lumen::read_file`)
the `lumen` namespace has no `data_dir` (called as `lumen::data_dir`); `files::data_dir` exists
```

Both surface at load for any function candela can type from that function's
own declaration, which is every handler whose parameters are annotated and
every function that takes none. A handler with a bare parameter is tried with
that parameter typed `any`; where its body does not compile that way, the build
warns, and the error itself surfaces at the first call that reaches it.

Write the import in every `.cdl` file that uses the surface. An app's candela
files join into one program and the declarations land once for the whole
program, so a repeated import costs nothing.

The prelude also declares the `window`, `document`, `history`, and `app` namespaces and
defines the `Node`, `Event`, `Signal<T>`, and `ArraySignal` method wrappers
described below, plus the `Color` record a color signal reads back as.

Types in signatures are candela types: `int`, `float`, `bool`, `string`, arrays
(`int[]`), and maps (`{string: float}`). A builtin with no return type returns
null.

### Dynamically-shaped builtins

A few builtins carry a value with no single concrete type: an array signal's
records, an `http` request, a `parse_json` result. Those are declared with a
`...` argument list and, where they return a value, the `any` return type. The
tables below give what each one takes and returns; the prelude declares them, so
an app calls them like any other builtin.

Read an `any` result with candela's `as` operator, `v as {string: any}`,
`v as any[]`, `v as string`, `v as int`, `v as float` or `v as bool`, and test
it with `is`, as in `v is {string: any}` or `v is int`. Compare with `null` to
test for a missing value: `v == null`.

A downcast collection keeps its entries typed `any`, which is what a parsed
document needs: `v as {string: any}` and `v as any[]` hand back a collection
that takes an `m[key] = value` or a `push` of any type, in any order, with no
wrapper function in between. The same goes the other way, so an entry read back
out is an `any` and needs its own downcast before you use it.

### Writing arguments

Two candela rules shape how you write a call. Each has the same remedy: bind
the value to a variable first.

- A map literal holds one value type. `{"id": "a", "n": 1}` is rejected; write
  `{"id": "a", "n": "1"}`, or build the value from `parse_json`.
- A builtin call nested inside another builtin's argument list mislays its
  arguments.

```rust
let rows = signal_array("rows");
let row = {"id": "a", "title": "First"};
rows.push(row);
lumen::signal_array_push("rows", {"id": "b"});   // literal straight to a builtin

let n = lumen::signal_array_len("rows");         // not nested in the next call
signal<int>("row_count").set(n);
```

## The candela standard library

The toolchain carries candela's own standard library, so a script imports a
module by name and gets the functions the candela documentation describes:

```rust
import "std/time";

fn on_start() {
    lumen::signal_set("started", string(time::now()));
}

fn main() {}
```

The methods of lists, maps and strings (`arr.map(f)`, `arr.sum()`, and the
rest) and the `Option` and `Result` enums are candela's prelude, which every
program has with no import.

The modules are read from disk when the program compiles, out of a `libs/`
directory beside the running executable. `lumenc package` copies that directory
into the folder it writes, so a shipped app resolves the same imports. A web
build compiles ahead of time, so the modules travel into the browser inside the
compiled image. `std/hash`, `std/math`, `std/random`, and `std/time` bind a C library on
the desktop; the browser runtime carries its own version of each, so they work
in a browser too, and a seeded `std/random` draws the same sequence there. A
`dylib` block of the app's own names a library the browser cannot open, and an
image that carries one does not load there.

## Code for one target

`@cfg(...)` in front of a declaration or a statement compiles it only for the
targets its condition names. Use it for code that belongs to one target, such
as a call into a module with only a [web half](web-addons.md), which the
desktop build does not have:

```rust
@cfg(web)
fn track(event: string) { analytics::send(event); }
@cfg(not(web))
fn track(event: string) {}

fn on_start() {
    track("opened");
    @cfg(desktop)
    print("running on the desktop");
}
```

Code whose condition is false is dropped before any name in it is looked up,
so the two `track` functions do not collide and `analytics` only has to exist
in the web build. Lumen turns on one flag per target:

| Flag | On when |
|------|---------|
| `web` | `lumenc web` compiles the app, for the browser, a build-time run and a server render |
| `desktop` | `lumenc run`, `build`, `bundle` and `package` compile the app |

`lumenc check` compiles the scripts once per target, each against that
target's [dependencies](lumen-toml.md#targetweb-and-targetdesktop) with that
target's flag on, and reports an error with the target it breaks. An app whose
web dependencies include a module with no web half has no web build, so its
check is the desktop's alone. The
conditions (`not`, `any`, `all`, `key = "value"`) are candela's; see
[conditional compilation](https://docs.lumenfx.dev/candela/language/conditional-compilation/).

## Lifecycle hooks

Define these as free functions. Each is optional; a missing hook is a no-op.

| Hook | Fires |
| --- | --- |
| `on_start()` | Once at app construction, before the first tick. No element is queryable yet: `node_get_by_id` returns `0`. |
| `on_ready()` | Once per mount, on the first tick after the element tree is published. Queries resolve here, including inside the `<if>` and `<for>` bodies the signals `on_start` wrote open. Re-armed after a hot reload, so it runs again on the fresh tree. |
| `on_close()` | Before the window closes: on its close button, an interrupt signal, or the app's own window close or quit. Return `false` to veto the close and keep the window open. |
| `on_archive_done(tag: string, dest: string, count: int)` | When an extraction started through the `lumen-archive` module finishes; `count` is the number of files written. |
| `on_archive_error(tag: string, message: string)` | When an extraction started through the `lumen-archive` module is refused or fails. |
| `on_audio_end(path: string)` | When a track played through the `lumen-audio` module reaches its end; `path` is the path passed to `audio_play`. |
| `main()` | candela's module entry point, run once at compile time. Keep it empty unless the app needs module-level setup. |

Across a hot reload the signal values, the `on(...)` routing table, and live
event bindings are preserved; the recompiled program picks them up.

## Event handlers

Each event dispatches to a global handler function named below. Handlers are
optional.

Annotate a handler's parameters with the types the table gives:

```rust
fn on_toggle(id: string, checked: bool) { }
```

Running from source works either way, because the compiler takes a bare
parameter's type from the first call. A compiled app has no compiler to do
that, so it records a call trampoline for each handler in the app's own script
file at build time, at the types its parameters declare. A bare parameter is
recorded as `any`, and `lumenc build`, `lumenc web` and `lumenc package` warn
once per function, naming every bare parameter it takes; `lumenc web --strict`
fails on that warning. A handler an imported script library declares gets no
trampoline, whatever it annotates, and is never called in a compiled app: write
the handlers in the app's own file.

Annotation is also what puts the handler's body in front of `lumenc check`.
Nothing in the script calls a handler, so the declared types are the only ones
its body can be compiled at ahead of the event: `check` and `build` compile the
body of every handler that annotates its parameters and report a mistake in it
the way they report one in `main`. A handler with a bare parameter is compiled
with it typed `any` instead; a mistake that shows at that type is a build
warning rather than an error, and the error itself appears at the first event,
as a runtime failure of the handler.

| Handler | Arguments |
| --- | --- |
| `on_click(id)` | The id of the nearest element at or above the click that has one. Fires on every click, the second of a quick pair included, as a DOM `click` does. |
| `on_double_click(id)` | Element id, as for `on_click`. Fires once for a quick pair of clicks, after the `on_click` of the second. |
| `on_long_press(id)` | Element id, as for `on_click`. |
| `on_toggle(id, checked)` | Element id, `bool`. |
| `on_slider(id, value)` | Element id, `float`. |
| `on_text_input(id, text)` | Element id, current text. Fires on every edit that changes the text, and once more on Enter commit. |
| `on_drop(target_id, payload)` | Drop-zone id, the drag's `text/plain` value, or its only value when it carries no text (a dropped file's `text/uri-list`). The DOM `drop` event carries every type. |
| `on_drag_start(source_id, payload)` | Drag-source id, its payload as for `on_drop`. |
| `on_file_dropped(id, path)` | Element id, dropped file path. Deprecated: a dropped file is a `drop` event carrying `text/uri-list`, and `on_drop` receives the uri. Removed in the next release. |
| `on_file_picked(tag, path)` | Dialog tag, chosen path. Empty path on cancel. |
| `on_files_picked(tag, paths)` | Dialog tag, paths joined with `\|`. |
| `on_folder_picked(tag, path)` | Dialog tag, chosen folder. |
| `on_hotkey(name)` | Registered hotkey name. |
| `on_hotkey_release(name)` | Registered hotkey name, on release of the chord. |
| `on_notification_action(id, action_id)` | Notification id, pressed button's action id. |
| `on_clipboard(tag, text)` | Read tag, clipboard text. Empty when the clipboard holds no text. |
| `on_menu(id)` | Menu item id. |
| `on_tray(id)` | Tray icon id. |
| `on_recent_files(tag, paths)` | Request tag, recorded paths joined with `\|`, most recent first. |
| `on_autostart_enabled(tag)` | Request tag; the app is set to launch at login. |
| `on_autostart_disabled(tag)` | Request tag; the app is not set to launch at login. |
| `on_second_instance(args)` | A second launch's command-line arguments, joined with `\|`. |
| `on_dialog_accepted(id)` | Dialog id. |
| `on_dialog_rejected(id)` | Dialog id. |
| `on_timer(name)` | Timer name. |
| `on_fetch(tag, body)` | Request tag, response body (2xx only). |
| `on_fetch_error(tag, message)` | Request tag, error text (transport failure or non-2xx). |
| `on_download_progress(tag, received, total)` | Download tag, bytes so far, the size the server declared or `-1`. Fires only for a transfer started by the `lumen-download` module. |
| `on_download_done(tag, path)` | Download tag, the path the downloaded file was written to. |
| `on_download_error(tag, message)` | Download tag, error text. |
| `on_process_stdout(tag, line)` | Tag given to `process::start`, one line the program wrote to standard output. |
| `on_process_stderr(tag, line)` | Tag, one line the program wrote to standard error. |
| `on_process_exit(tag, code)` | Tag, the program's exit code as an `int`. Always the last event for a tag. |

### Per-element routing

```rust
lumen::on(event: string, id: string, handler: string)
```

Routes one `(event, id)` pair to the script function named `handler`, bypassing
the global handler for that pair only. `event` is the name without the `on_`
prefix (`"click"`, `"toggle"`, `"timer"`, `"file_picked"`, ...). A handler
registered for `save` also matches template-instance ids ending in `:save`.

The routed function takes what the global handler takes, so a `click` route is
`fn handle_save(id: string)` and a `toggle` route is
`fn handle_flag(id: string, checked: bool)`. Annotate it the same way.

```rust
lumen::local_id(source: string, suffix: string) -> string
```

Returns the id of the sibling `suffix` inside the same template instance as
`source`: `local_id("user-card:save", "status")` is `"user-card:status"`. A
source with no instance prefix returns `suffix` unchanged. Use it inside a
handler to reach the other elements of the instance that fired it.

## Signals

Signals are the named reactive cells markup binds to with `bind-text` and
friends.

| Builtin | Returns | Behaviour |
| --- | --- | --- |
| `lumen::signal_get(name: string)` | `string` | Read as a string. Empty when never written. |
| `lumen::signal_set(name: string, value: string)` | | Write a string. |
| `lumen::signal_get_int(name: string)` | `int` | Read as an integer. `0` on miss or a non-numeric value. |
| `lumen::signal_set_int(name: string, value: int)` | | Write an integer. |
| `lumen::signal_get_float(name: string)` | `float` | Read as a float. `0.0` on miss or a non-numeric value. |
| `lumen::signal_set_float(name: string, value: float)` | | Write a float. |
| `lumen::signal_get_bool(name: string)` | `bool` | Read as a boolean. `false` on miss or an unparseable value. |
| `lumen::signal_set_bool(name: string, value: bool)` | | Write a boolean. |
| `lumen::signal_set_color(name: string, hex: string)` | | Write a hex color: `#rgb`, `#rgba`, `#rrggbb`, or `#rrggbbaa`. The alpha-free forms are opaque. Unparseable input is ignored. |
| `lumen::signal_get_color(name: string)` | `{string: int}` | Read a color as an `{ r, g, b, a }` map of 0-255 channels. Empty when the signal holds no color. |
| `lumen::signals_all()` | `{string: string}` | The whole signal set as a name-to-value map. |

The four typed setters are the marshalling layer the signal handle below calls;
reach for the handle instead, which carries the type once instead of in every
call name.

A getter converts across the scalar types: an integer cell read through
`signal_get_float` yields the same number as a float, and a string cell parses.

A color signal is a typed cell, not a string: CSS reads it as a color, so
writing `"#ff8800"` to `accent` recolors everything bound to `accent`.

### The signal handle

`signal<T>(name)` is the spelling to reach for. The type argument says what the
cell holds, and that is what makes one `get` / `set` pair enough: `get` returns
that type and `set` takes it.

```rust
import "lumen.cdl";

fn on_start() {
    signal<int>("clicks").set(0);
}

fn bump(ev: int) {
    let clicks = signal<int>("clicks");
    clicks.set(clicks.get() + 1);
}

fn main() {}
```

| Handle | `get` returns | `set` takes |
| --- | --- | --- |
| `signal<int>(name)` | `int` | `int` |
| `signal<float>(name)` | `float` | `float` |
| `signal<bool>(name)` | `bool` | `bool` |
| `signal<string>(name)` | `string` | `string` |
| `signal<Color>(name)` | `Color`, the `{ r, g, b, a }` record of 0-255 channels. A cell holding no color reads as transparent black. | the hex form: `#rgb`, `#rgba`, `#rrggbb`, or `#rrggbbaa` |
| `signal<any>(name)` | `any` | `string` |

The handle holds only the name and calls the builtins above, so it reaches the
same cells they do. There is no default value: seed a cell by writing it once.

Write the type argument wherever the cell's type is known: it is what makes
`get` hand back that type and `set` take it. A bare `signal("clicks")` pins
nothing, and a type parameter nothing pins is `any`, so it is the same handle
as `signal<any>("clicks")`: reads come back as `any` and writes go through the
string sink. That is the form for a cell whose type is not fixed.

### Array signals

An array signal is the reactive list `<for each="name">` renders, one element
per item. An item is usually a record, a string-keyed map whose fields `<for>`
binds by name. An item that is not a map renders as a one-field `value` row, so
`<for>` binds it as `value`; the array itself keeps the item as pushed, and
`signal_array_get` and `signal_array_all` return it unchanged.

| Builtin | Returns | Behaviour |
| --- | --- | --- |
| `lumen::signal_array_set(name: string, items: any)` | | Replace the whole array with a list of items. |
| `lumen::signal_array_push(name: string, item: any)` | | Append one item. |
| `lumen::signal_array_get(name: string, index: int)` | `any` | One item by zero-based index, as pushed; null when out of range. |
| `lumen::signal_array_all(name: string)` | `any` | Every item, as a list. |
| `lumen::signal_array_len(name: string)` | `int` | Item count. |
| `lumen::signal_array_remove(name: string, index: int)` | | Drop the item at `index`. An out-of-range index does nothing. |
| `lumen::signal_array_clear(name: string)` | | Empty the array. |

`signal_array(name)` wraps the name so the same calls read as methods:

```rust
import "lumen.cdl";

fn on_start() {
    let rows = signal_array("rows");
    let first = {"id": "a", "title": "Alpha"};
    rows.push(first);
    let back = rows.get(0) as {string: any};
}

fn main() {}
```

Methods: `set`, `push`, `get`, `all`, `len`, `remove`, `clear`.

Field values are stringified on the way into the rendered row, so a record built
from a map literal carries strings. A record from `parse_json`, a response body,
or the host side keeps every field's own type when you read it back with
`signal_array_get`.

### Validation state

```rust
lumen::is_valid(id: string) -> bool
```

Whether the element with that `id` currently passes validation. The runtime
writes the backing `valid:<id>` signal each tick from the element's validation
rules; an element that carries none reads as valid.

### Derived signals

```rust
lumen::derive(name: string, deps: string[], f: string)
```

Registers a computed signal `name`, recomputed by the script function named `f`
whenever any signal in `deps` changes. `f` receives the dependency values in
`deps` order and returns the new value. A host function takes only the values
that marshal across the boundary, and a candela function is not one of them, so
the recompute body is referenced by name rather than passed.

Declare each parameter as the type the cell holds, or as `any`. A cell written
through `signal<int>` arrives as an `int`, `signal<float>` as a `float`,
`signal<bool>` as a `bool`, and `signal<string>` as a `string`; the conversions
a getter performs do not apply here, so `fn f(n: float)` on an `int` cell is a
type error. `any` takes whatever the cell holds and is the safe choice when a
signal's type is not fixed:

```rust
fn calc_label(n: any) {
    return "clicks: " + string(n);
}
```

A derivation runs once after registration, then on every change to a
dependency. A dependency can be an array signal: setting it, pushing to it, or
removing from it recomputes the derivation, which receives the items as a
list. Derived-of-derived chains settle within the same tick. A derivation
that errors, including an internal engine crash mid-evaluation, is contained
the same way a failed call is: the app keeps running, that one recompute is
skipped, and the derivation is retried on the next tick, so a parameter type
that never matches fails and logs on every tick for the life of the app.

## Timers

| Builtin | Behaviour |
| --- | --- |
| `lumen::set_timeout(name: string, ms: int)` | One-shot timer; fires `on_timer(name)` after `ms` milliseconds. |
| `lumen::set_interval(name: string, ms: int)` | Repeating timer; fires `on_timer(name)` every `ms` milliseconds. |
| `lumen::cancel_timer(name: string)` | Cancel the named timer. |

Timer names are unique: setting a timer with an existing name replaces it.
Negative delays clamp to zero. Cancelling from inside the timer's own handler
takes effect before the next fire.

## Frame callbacks

| Builtin | Behaviour |
| --- | --- |
| `lumen::request_frame()` | Ask for one `on_frame(dt)` call on the next tick. |

One request buys one callback. A handler that wants to keep animating asks
again from inside itself, and an animation that is finished simply stops
asking, which parks the app. `dt` is the seconds since the previous callback,
capped so a stalled tick slows an animation instead of teleporting it, and
zero on the frame that starts a loop because no interval has passed yet.

```candela
fn on_ready() {
    lumen::request_frame();
}

fn on_frame(dt: float) {
    let angle = signal<float>("angle");
    angle.set(angle.get() + dt * 2.0);
    lumen::request_frame();
}
```

Use this rather than a repeating timer for anything visual: a timer fires on a
wall-clock schedule that has nothing to do with when the app draws.

## Animations

Play keyframes on an element from a script, the Web Animations API's
`element.animate`. See [animation](../guides/animations.md#from-a-script) for
how the keyframes and the options read.

| Function | Behaviour |
| --- | --- |
| `animations::animate(id: string, keyframes: {string: string}[], options: animations::AnimateOptions) -> int` | Animate the element with that `id`; returns the animation's handle. |
| `animations::play(animation: int)` | Play it, or start it over once it has finished. |
| `animations::pause(animation: int)` | Hold it where it is. |
| `animations::reverse(animation: int)` | Play it the other way from where it is. |
| `animations::finish(animation: int)` | Jump to its end. |
| `animations::cancel(animation: int)` | Stop it and take its values off the element. |
| `animations::set_current_time(animation: int, ms: float)` | Seek to that many milliseconds into its timeline. |
| `animations::set_playback_rate(animation: int, rate: float)` | Play it at that rate: `2.0` twice as fast, `-1.0` backwards. |
| `animations::current_time(animation: int) -> float` | Milliseconds into its timeline. |
| `animations::playback_rate(animation: int) -> float` | The rate it plays at. |
| `animations::play_state(animation: int) -> string` | `running`, `paused`, `finished`, or `idle` once cancelled. |

`animations::AnimateOptions` has `duration: float = 0.0`, `delay: float = 0.0`,
`iterations: float = 1.0` (negative runs forever), `direction: string =
"normal"`, `fill: string = "none"` and `easing: string = "linear"`. Keyframe
values are strings, as in a stylesheet.

```candela
let a = animations::animate("toast",
    [{"opacity": "0", "transform": "translateY(8px)"}, {"opacity": "1", "transform": "none"}],
    animations::AnimateOptions { duration: 180.0, easing: "ease-out", fill: "forwards", .. });
```

## Query and traverse the element tree

Node handles are `int` ids; `0` means "no node". Reads resolve against the
snapshot rebuilt each tick, so a handle to a removed element reads as invalid.

| Builtin | Returns | Behaviour |
| --- | --- | --- |
| `lumen::node_query(selector: string)` | `int[]` | Every element matching a CSS selector, document order. |
| `lumen::node_get_by_id(id: string)` | `int` | Element with that `id`, or `0`. |
| `lumen::node_document()` | `int` | The document root. |
| `lumen::node_parent(node: int)` | `int` | Parent, or `0`. |
| `lumen::node_first_child(node: int)` | `int` | First child, or `0`. |
| `lumen::node_last_child(node: int)` | `int` | Last child, or `0`. |
| `lumen::node_next(node: int)` | `int` | Next sibling, or `0`. |
| `lumen::node_prev(node: int)` | `int` | Previous sibling, or `0`. |
| `lumen::node_children(node: int)` | `int[]` | Children in document order. |
| `lumen::node_closest(node: int, selector: string)` | `int` | Nearest ancestor-or-self matching the selector, or `0`. |
| `lumen::node_valid(node: int)` | `bool` | Whether the handle is in the current snapshot. |

## Mutate the element tree

Mutations queue a command applied later in the same tick.

| Builtin | Returns | Behaviour |
| --- | --- | --- |
| `lumen::node_spawn(tag: string)` | `int` | Create a detached element. The handle is valid for the rest of the tick; attach it before the tick ends. |
| `lumen::node_clone_deep(source: int)` | `int` | Deep-clone a subtree into a fresh detached element. |
| `lumen::node_set_attr(node: int, name: string, value: string)` | | Set an attribute. `id`, `class`, `text`, and `disabled` route to their typed component; anything else lands in the attribute map. |
| `lumen::node_remove_attr(node: int, name: string)` | | Remove an attribute. |
| `lumen::node_set_id(node: int, id: string)` | | Set the `id` attribute. |
| `lumen::node_set_text(node: int, text: string)` | | Replace the text content. |
| `lumen::node_set_inner_markup(node: int, markup: string)` | | Replace the children with a parsed markup fragment. Do not feed untrusted content. A no-op when the app runs from a precompiled artifact, which links no parser. |
| `lumen::node_class_add(node: int, class: string)` | | Add one class. |
| `lumen::node_class_remove(node: int, class: string)` | | Remove one class. |
| `lumen::node_class_toggle(node: int, class: string)` | | Toggle one class. |
| `lumen::node_set_class(node: int, classes: string)` | | Replace the whole class list. |
| `lumen::node_set_style(node: int, name: string, value: string)` | | Set one inline style property. |
| `lumen::node_style_remove(node: int, name: string)` | | Remove one inline style property. |
| `lumen::node_append(parent: int, child: int)` | | Append `child` under `parent`. |
| `lumen::node_insert_before(parent: int, child: int, reference: int)` | | Insert `child` before `reference` under `parent`. A `reference` of `0` appends. |
| `lumen::node_set_parent(node: int, parent: int)` | | Reparent `node` under `parent`. |
| `lumen::node_move_to(node: int, parent: int)` | | Same as `node_set_parent`. |
| `lumen::node_replace_with(old: int, new: int)` | | Replace `old` with `new`, despawning `old`'s subtree. |
| `lumen::node_remove(node: int)` | | Detach and despawn the element and its subtree. |

## Markup blocks

An `lmn!( ... )` block is markup a candela function returns. It compiles to a
fragment when the app is built, and the call instantiates that fragment, so a
running app parses no markup. For what goes inside a block and how components
compose, see [composition](../guides/composition.md#components).

| Builtin | Returns | Behaviour |
| --- | --- | --- |
| `lumen::fragment_spawn(key: string, args: string[], children: int[])` | `int` | Instantiate the compiled fragment `key` into a detached node. `args` is flattened name/value pairs; `children` are the nodes its slots take, in slot order. This is what an `lmn!` block expands to; call it directly only against a key you know. |
| `lumen::mount(node: int)` | | Put `node` at the app root. |

The block itself is the surface to write against:

```rust
fn Home(name: string) {
    return lmn!(<label class="home" text="home for $name"/>);
}

fn on_ready() {
    lumen::mount(Home("bob"));
}

fn main() {}
```

A block obeys three rules the compiler enforces:

- **One root element.** A call returns one node.
- **Arguments are static.** `$name` substitutes once, when the instance is
  built. Something that changes while the app runs is a `bind-*` attribute
  inside the block.
- **A handle is valid for the tick it was minted in.** Attach what a component
  returns before the tick ends, the same as a `node_spawn` handle.

A component element inside a block is a use site, not a call: the build
resolves it against the component it names. Where that component returns its
block and nothing else, and reads only its own parameters, the block is put in
the tree at build time. Where it works a value out or picks between blocks, the
build leaves a marker and the runtime fills it by calling the function on the
first tick, before the tree is drawn. A `.lmn` file writes the same element and means the same thing; see
[composition](../guides/composition.md#when-the-subtree-appears).

`lumenc check` and `lumenc build` both read every block in the app's scripts, so
a malformed one fails ahead of the run.

## Read element state

| Builtin | Returns | Behaviour |
| --- | --- | --- |
| `lumen::node_get_attr(node: int, name: string)` | `string` | One attribute value; empty when absent. |
| `lumen::node_text(node: int)` | `string` | Text content. |
| `lumen::node_id(node: int)` | `string` | The `id` attribute. |
| `lumen::node_class_contains(node: int, class: string)` | `bool` | Whether the class list contains `class`. |
| `lumen::node_style_get(node: int, prop: string)` | `string` | One inline style override. |
| `lumen::node_computed_style(node: int, prop: string)` | `string` | One resolved style property after the cascade. |
| `lumen::node_computed_style_all(node: int)` | `{string: string}` | Every resolved style property. Spelled apart from `node_computed_style` because a candela host function takes one arity per name. |
| `lumen::node_inline_style(node: int)` | `{string: string}` | Every inline style override. |
| `lumen::node_attrs(node: int)` | `{string: string}` | Every attribute. |
| `lumen::node_classes(node: int)` | `string[]` | The class list. |

## Introspection

| Builtin | Returns | Behaviour |
| --- | --- | --- |
| `lumen::node_rect(node: int)` | `{string: float}` | Post-layout border box: `x`, `y`, `width`, `height`, `client_x`, `client_y`. Local `x` / `y` are relative to the parent; `client_*` are window coordinates. |
| `lumen::node_content_rect(node: int)` | `{string: float}` | Same keys, for the content box (padding and border removed). |
| `lumen::node_scroll(node: int)` | `{string: float}` | `x`, `y`, `max_x`, `max_y`. |
| `lumen::node_is_visible(node: int)` | `bool` | Effective visibility. |
| `lumen::node_z_index(node: int)` | `int` | Resolved stacking order. |
| `lumen::node_entity_id(node: int)` | `{string: int}` | `index` and `generation` of the backing entity. |
| `lumen::node_components(node: int)` | `string[]` | Names of the introspectable components on the element. |
| `lumen::node_component(node: int, name: string)` | `{string: string}` | Field map of one component. Empty for an absent or non-introspectable name. |
| `lumen::node_outer_markup(node: int)` | `string` | The subtree serialized to markup text. |
| `lumen::node_inner_markup(node: int)` | `string` | The children serialized to markup text. |
| `lumen::matched_rules(node: int)` | `any` | The stylesheet rules that matched the node, ascending in cascade order (last wins). Each record is `{ selector, specificity, source, source_order, declarations }`, where `specificity` is a three-int list and `declarations` a property-to-value map. |
| `lumen::dump_tree()` | `string` | Whole-tree structural dump. |
| `lumen::pointer_state()` | `{string: string}` | `x`, `y`, `inside`, `buttons`, `shift`, `ctrl`, `alt`, `super`. Values are stringified. |
| `lumen::frame_info()` | `{string: float}` | `frame`, `dt_ms`, `dirty_count`. |

The introspectable components are `LayoutBox`, `Visuals`, `Opacity`, `ZIndex`,
`Visible`, `TextContent`, `LumenClasses`, `LumenAttributes`, `InlineStyle`, and
`Style`.

## Element events

Bind a handler to one element and one event type. Binding returns a token; pass
it to `event_off` to unbind.

| Builtin | Returns | Behaviour |
| --- | --- | --- |
| `lumen::event_on(node: int, event_type: string, handler: string)` | `int` | Bind `handler` (a function name) for the bubble phase. Returns the off token, or `0` for an unknown node. |
| `lumen::event_on_capture(node: int, event_type: string, handler: string)` | `int` | Same, for the capture phase. |
| `lumen::event_off(token: int)` | | Unbind. |
| `lumen::node_set_pointer_capture(node: int, pointer: int)` | | Send that pointer's events to `node` until its last button comes up. Does nothing while no button is held. |
| `lumen::node_release_pointer_capture(node: int, pointer: int)` | | Give the pointer back to hit testing, when `node` holds it. |
| `lumen::node_has_pointer_capture(node: int, pointer: int)` | `bool` | Whether `node` holds the pointer, counting a capture set in the running handler. |
| `lumen::node_request_pointer_lock(node: int)` | | Lock the pointer to `node`: the cursor hides and stays put, and pointer moves carry the motion. Granted only to the focused element, during or just after a key or button press; `pointerlockchange` or `pointerlockerror` on `node` answers. |

The handler takes one parameter, the event id, for every event type:
`fn handle_click(ev: int)`. Annotate it the same way, and read the event
through the accessors below:

| Accessor | Returns | Value |
| --- | --- | --- |
| `lumen::event_target(ev: int)` | `int` | The element the event originated on. |
| `lumen::event_current_target(ev: int)` | `int` | The element whose handler is running. |
| `lumen::event_type(ev: int)` | `string` | Event type name. |
| `lumen::event_key(ev: int)` | `string` | Key name for keyboard events. |
| `lumen::event_code(ev: int)` | `string` | Where the key sits, by the DOM `code` name (`"KeyW"`, `"ShiftLeft"`, `"Numpad1"`): the same key on every layout, which is what a game binds movement to. |
| `lumen::event_value(ev: int)` | `string` | Text value for `input` / `change` / `submit`. |
| `lumen::event_types(ev: int)` | `string[]` | The MIME types a drag event carries (`"text/plain"`, `"application/x-asset"`), in the order they were set; empty for other events. |
| `lumen::event_get_data(ev: int, kind: string)` | `string` | What a drag event carries under a MIME type, as text; `""` when it carries none. Case and parameters do not count, and `"text"` / `"url"` stand for `text/plain` / `text/uri-list`. |
| `lumen::event_set_data(ev: int, kind: string, value: string)` | `bool` | In a `dragstart` handler, put a value in the drag under a MIME type, replacing what it carried there. Answers `false` in any other handler. |
| `lumen::event_detail(ev: int)` | `any` | What a module's custom event carries, a `rangechange`'s `first` / `last`, or a popover `toggle`'s `old_state` / `new_state`: a map, empty for the other built-in events. Unwrap it with `as {string: any}`. |
| `lumen::event_button(ev: int)` | `int` | The web `button` code: `0` primary, `1` middle, `2` secondary, `3` back, `4` forward, `5` pen eraser, `-1` none (a move). |
| `lumen::event_buttons(ev: int)` | `int` | Buttons held, as a mask: `1` primary, `2` secondary, `4` middle, `8` back, `16` forward, `32` eraser. |
| `lumen::event_pointer_id(ev: int)` | `int` | The pointer's id; the mouse is `1`, each touch and pen has its own. |
| `lumen::event_pointer_type(ev: int)` | `string` | `"mouse"`, `"pen"`, or `"touch"`. |
| `lumen::event_is_primary(ev: int)` | `bool` | Whether the pointer is the primary one of its kind. |
| `lumen::event_pressure(ev: int)` | `float` | Normalized pressure, `0` to `1`; `0.5` while pressed on a device without a sensor. |
| `lumen::event_tangential_pressure(ev: int)` | `float` | Normalized barrel pressure, `-1` to `1`. |
| `lumen::event_tilt_x(ev: int)` / `lumen::event_tilt_y(ev: int)` | `float` | Pen tilt toward the right and toward the user, `-90` to `90` degrees. |
| `lumen::event_twist(ev: int)` | `float` | Pen rotation about its axis, `0` to `359` degrees. |
| `lumen::event_width(ev: int)` / `lumen::event_height(ev: int)` | `float` | Contact size in logical pixels; `1` for a point device. |
| `lumen::event_x(ev: int)` / `lumen::event_y(ev: int)` | `float` | Pointer position relative to the target's top-left as it is painted, scrolling included. |
| `lumen::event_client_x(ev: int)` / `lumen::event_client_y(ev: int)` | `float` | Pointer position in window coordinates. |
| `lumen::event_movement_x(ev: int)` / `lumen::event_movement_y(ev: int)` | `float` | How far the pointer moved since its previous move, in logical pixels. Under a pointer lock the position stays put and these carry the device's motion. |
| `lumen::event_delta_x(ev: int)` / `lumen::event_delta_y(ev: int)` | `float` | Wheel delta in logical pixels. As in the DOM, positive `delta_y` scrolls down (the wheel turned toward the user) and positive `delta_x` scrolls right. |
| `lumen::event_delta_mode(ev: int)` | `int` | The unit the wheel reported its delta in, the DOM `deltaMode`: `0` pixels (a touchpad), `1` lines (a wheel turning in notches), `2` pages. The delta itself is in pixels either way. |
| `lumen::event_shift(ev: int)` / `_ctrl` / `_alt` / `_super` | `bool` | Modifier state. |
| `lumen::event_prevent_default(ev: int)` | | Cancel the default action. |
| `lumen::event_stop_propagation(ev: int)` | | Stop the event reaching further elements. |
| `lumen::event_stop_immediate_propagation(ev: int)` | | Stop the event entirely, including other handlers on this element. |

### Event types

`click`, `dblclick`, `contextmenu`, `pointerdown`, `pointerup`, `pointermove`,
`pointercancel`, `pointerenter`, `pointerleave`, `gotpointercapture`,
`lostpointercapture`, `wheel`, `keydown`, `keyup`, `input`, `change`, `focus`,
`blur`, `submit`, `scroll`, `rangechange`, `pointerlockchange`,
`pointerlockerror`, `beforetoggle`, `toggle`, `dragstart`, `dragenter`,
`dragover`, `dragleave`, `drop`, `dragend`.
`dragstart` and `dragend` fire on the element an in-app drag began on; the
other four on the drop target under the pointer whose `accept` list takes the
drag. A `dragstart` handler's `prevent_default` cancels the drag.

A module adds event types of its own, under names it chooses (a dock's
`layoutchange`, `panelclose`), raised on its elements and dispatched the same
way; the module's documentation lists them and says which bubble and which a
handler can cancel with `prevent_default`. They carry a detail map, which a
built-in event leaves empty, except `rangechange`.

`rangechange` fires on a `<for virtualized="true">` each time the items it has
mounted change: a scroll moves its window, a grid's column count changes, or
the list grows or shrinks. Its detail is `{first, last}`, item indices with
`first` inclusive and `last` exclusive, so a handler loads thumbnails for those
items and nothing else. A web build mounts the whole list and does not fire
it.

A CSS animation raises `animationstart`, `animationiteration`,
`animationend` and `animationcancel` on its element, on the desktop and in a
web build alike. They bubble, cannot be cancelled, and carry
`animation_name`, `elapsed_time` (seconds) and `pseudo_element` in their
detail. An animation a script started with `animations::animate` raises
`animationend` and `animationcancel`, with an empty `animation_name` and its
handle under `animation`.

Dispatch runs capture (root down to the target), then the target, then bubble
(target up to the root). `focus`, `blur`, `pointerenter`, `pointerleave`,
`scroll` and `rangechange` do not bubble. `keydown` and `keyup` target the
focused element, or the document root when nothing is focused.

`pointerenter` fires on an element when the pointer reaches it or one of its
descendants, outermost element first, and `pointerleave` when the pointer is
over neither, innermost first, as on the web: moving from a button onto its
icon fires `pointerenter` on the icon and nothing on the button.

A pointer event targets the element under its pointer. After
`node_set_pointer_capture(node, pointer_id)` on an element, that pointer's events go to
the element until its last button comes up, wherever the pointer moves;
`gotpointercapture` fires on the element before the first of them and
`lostpointercapture` after the release. A touch is captured by the element it
went down on. `pointercancel` replaces `pointerup` when the system takes a
touch or pen over mid-gesture.

`node_request_pointer_lock(node)` asks for the pointer lock, the way a 3D view
or a game takes the mouse: the cursor hides and stays where it is, the
mouse's events go to `node` wherever the pointer is, and `event_movement_x` /
`event_movement_y` carry the motion. The lock is granted only to the element
that has focus, during or just after a press of a key or a button (a click on
the element is both). Escape always ends it, and so does the window losing
focus or the element going away. `pointerlockchange` fires on the element
that took the lock and on the one that lost it; `pointerlockerror` fires on
an element that was refused. On X11 and Windows, where the platform only
confines the pointer, the cursor is confined, hidden and put back in the
middle after each move, which is the same to a script.

`input` fires per keystroke: every edit that changes the text raises one,
carrying the buffer as it stands after that edit. Text an input method commits
is an edit like a keystroke. A caret move raises nothing.
A color field raises `input` for every color it moves to and `change` when its
panel closes on a new one, with the color in `value`: `#rrggbb`, or
`color(srgb r g b / a)` on a field with `alpha`. A `<checkbox>`, `<toggle>` or
`<switch>` the user flips raises `input` and then `change`, with `true` or
`false` in `value`. A `<slider>` raises `input` for every value it moves to and
`change` when the user settles on one: a click, a key, a wheel notch, or the
release that ends a drag. A `<dropdown>` raises `input` and then `change` when
the user picks an option other than the one it holds, with the option's value,
and a `<radio>` the user chooses raises them on itself, with its `value`.
A script or a binding that sets any of these raises nothing.
On a text field, `change` and `submit` come from the commit signal, so they fire
when the field is committed with Enter. Leaving a field after an edit that was
not committed raises `change` without `submit`, just before `blur`.

`contextmenu` fires when the user asks for a context menu: a right click on the
element under the pointer (on the press, or the release on Windows), the
ContextMenu key or Shift+F10 on the focused element, or an assistive
technology's request. Its position is the pointer for a right click and just
below the element's left edge otherwise, and `button` is `2` for a right click
and `0` otherwise. A desktop window opens no menu of its own, so open one from
the handler with `open_menu_at`.

Two types have a default action: `click` (link navigation) and `contextmenu`
(the browser's own menu, in a web build). `prevent_default` skips it.

In a web build the pointer events come from the browser's Pointer Events, so a
touch or a pen raises the same `pointerdown` and `pointerup` a mouse does, with
the browser's readings for pressure, tilt and the rest, and a capture is handed
to the browser's own `setPointerCapture`. Pointer lock is not available in a
web build yet.
`event_x` and `event_y` are measured from the target's box as the browser
places it when the event happens. The page scrolls under a `wheel` handler as
it does without one. A `click` handler on a link runs before the browser
follows the link, so `prevent_default` keeps it on the page there too.

## Method sugar

The prelude wraps a raw handle in a `Node` or `Event` struct so calls read as
methods. The free functions above keep working on raw handles.

```rust
import "lumen.cdl";

fn on_ready() {
    let list = get_by_id("list");
    let row = create("row");
    row.add_class("item");
    row.set_text("hello");
    list.append(row);
    row.on("click", "handle_row");
}

fn handle_row(ev: int) {
    let e = event(ev);
    e.prevent_default();
}

fn main() {}
```

Constructors: `node(handle)`, `event(handle)`, `wrap_nodes(handles)`,
`create(tag)`, `get_by_id(id)`, `document_node()`, `query(selector)`.

`Node` methods mirror the `node_*` builtins with the prefix dropped, except
for the class calls and the whole-map style read, which carry the DOM-style
names every host uses: `exists`, `valid`, `parent`, `first_child`,
`last_child`, `next`, `prev`, `children`, `closest`, `clone_deep`, `set_attr`,
`remove_attr`, `set_id`, `set_text`, `set_inner_markup`, `add_class`,
`remove_class`, `toggle_class`, `set_class`, `set_style`, `style_remove`,
`remove`, `append`, `insert_before`, `set_parent`, `move_to`, `replace_with`,
`get_attr`, `text`, `id`, `has_class`, `style_get`, `computed_style`,
`computed_style_all`, `is_visible`, `z_index`, `classes`, `components`,
`outer_markup`, `inner_markup`, `on`, `on_capture`, `set_pointer_capture`,
`release_pointer_capture`, `has_pointer_capture`, `request_pointer_lock`.
`exists()` tests the
handle against `0`; `valid()` tests it against the current snapshot.

`ArraySignal` methods mirror the `signal_array_*` builtins with the prefix
dropped: `set`, `push`, `get`, `all`, `len`, `remove`, `clear`. Construct one
with `signal_array(name)`.

`Signal<T>` has one pair, `get` and `set`, and the type argument picks which
builtin each reaches. Construct one with `signal<int>(name)` and its siblings;
the table under [Signals](#signals) lists what each type argument reads and
writes.

`Event` methods: `target`, `current_target`, `event_type`, `key`, `code`,
`value`, `detail`, `button`, `x`, `y`, `client_x`, `client_y`, `movement_x`,
`movement_y`, `delta_x`, `delta_y`, `delta_mode`,
`pointer_id`, `pointer_type`, `is_primary`, `buttons`, `pressure`,
`tangential_pressure`, `tilt_x`, `tilt_y`, `twist`, `width`, `height`, `shift`,
`ctrl`, `alt`, `super_key`, `prevent_default`, `stop_propagation`,
`stop_immediate_propagation`, `off`.

One more helper builds a list row in a single call:

```rust
lm_append(parent, tag, cls, text) -> int
```

It creates a `tag` element, applies `cls` and `text` when they are non-empty,
appends the result under `parent`, and returns the new handle.

## window, document, history, app

Each is its own host namespace, declared by the same prelude import.

The window functions act on the current window: the window of the event
being handled, else the app's main window. The window setters ask for a
change, which the window takes after the tick:
the getters report what the window has, so a new title or size reads back on a
later tick. The window manager may refuse or adjust a size; a tiling window
manager sizes windows itself. A maximized window is restored to take a new
size.

| Builtin | Returns | Behaviour |
| --- | --- | --- |
| `window::set_href(path: string)` | | Navigate to a page path. |
| `window::href()` | `string` | The current page path. |
| `window::reload()` | | Re-navigate to the current page. |
| `window::title()` | `string` | The title the window has. |
| `window::set_title(title: string)` | | Ask for a new window title. |
| `window::dpr()` | `float` | Device pixel ratio of the monitor; a root `zoom` does not change it. |
| `window::size()` | `float[]` | `[width, height]` the window has, in logical pixels. |
| `window::set_size(width: float, height: float)` | | Ask for a new window size, in logical pixels. A maximized window is restored first. Both sides must be positive. |
| `window::close()` | | Close the window. `on_close` runs first and can keep it open; closing the main window ends the app unless `[app] quit = "explicit"`. |
| `window::location_path()` | `string` | The current page path. |
| `window::location_query()` | `string` | The query string of the request the document is being rendered for, without the leading `?`. |
| `window::location_hash()` | `string` | The fragment of the request the document is being rendered for, without the leading `#`. |
| `history::back()` | | Step one entry back. |
| `history::forward()` | | Step one entry forward. |
| `history::go(delta: int)` | | Step `delta` entries; negative goes back. |
| `document::root()` | `int` | The document root. |
| `document::query(selector: string)` | `int[]` | Matching elements, document order. |
| `document::get_by_id(id: string)` | `int` | Element with that `id`, or `0`. |
| `document::focused()` | `int` | The focused element, or `0`. |
| `document::hovered()` | `int` | The innermost element under the pointer, or `0`. |
| `document::create(tag: string)` | `int` | Create a detached element. |
| `document::exit_pointer_lock()` | | End the pointer lock, whoever holds it. |
| `document::pointer_lock_element()` | `int` | The element holding the pointer lock, or `0`. |
| `app::quit()` | | Quit the app. `on_close` runs first and can cancel the quit. |

## Page navigation

| Builtin | Returns | Behaviour |
| --- | --- | --- |
| `lumen::page(path: string)` | | Navigate to a page path (`"settings"`, `"/user/7"`, `"/"`). |
| `lumen::page_current()` | `string` | The active page key. Spelled apart from `page` because a candela host function takes one arity per name. |
| `lumen::page_back()` | | Step one entry back in the page history. |
| `lumen::page_forward()` | | Step one entry forward. |

See [Pages](../guides/pages.md) for the file layout these paths resolve against.

## Dialogs

Each opens a native dialog and delivers the result to the matching handler,
keyed by `tag`. A cancelled dialog still fires once, with an empty path.

| Builtin | Behaviour |
| --- | --- |
| `lumen::pick_file(tag: string)` | Open-file dialog; fires `on_file_picked(tag, path)`. |
| `lumen::pick_files(tag: string)` | Multi-select dialog; fires `on_files_picked(tag, paths)` with paths joined by `\|`. |
| `lumen::pick_folder(tag: string)` | Folder picker; fires `on_folder_picked(tag, path)`. |
| `lumen::save_file(tag: string, default_name: string)` | Save dialog seeded with `default_name`; fires `on_file_picked(tag, path)`. |
| `lumen::pick_file_filtered(tag: string, spec: string)` | Open-file dialog with extension filters. `spec` is pipe-separated `Label:ext1,ext2` groups; a `*` extension means no filter. |

## OS integration

| Builtin | Behaviour |
| --- | --- |
| `lumen::notify(title: string, body: string)` | Show an OS notification. |
| `lumen::notify_ex(id: string, title: string, body: string, options: string, actions: string)` | Show an OS notification. `options` is pipe-separated `key:value` entries, where `icon` takes a themed name or path and `urgency` takes `"low"`, `"normal"`, or `"critical"`. `actions` is pipe-separated `id:Label` buttons; a press fires `on_notification_action(id, action_id)`. An empty string in either position means the defaults. |
| `lumen::clipboard_write(text: string)` | Put `text` on the system clipboard. |
| `lumen::clipboard_read(tag: string)` | Request the clipboard text; fires `on_clipboard(tag, text)` on the next tick. |
| `lumen::copy_image(path: string)` | Copy the image at `path` to the system clipboard. Relative paths resolve against the app directory. |
| `lumen::save_clipboard_image(path: string)` | Write the clipboard image to `path` as PNG. Relative paths resolve against the app directory. |
| `lumen::tray_icon(id: string, icon_path: string, tooltip: string)` | Register or replace a tray icon; clicks fire `on_tray(id)`. An empty tooltip disables it. A relative `icon_path` resolves against the app directory. |
| `lumen::tray_icon_menu(id: string, icon_path: string, tooltip: string, menu: string, template: bool)` | Register a tray icon with a context menu, given as pipe-separated `id:Label` entries where `-` is a separator; a pick fires `on_menu(id)`. `template` is the macOS monochrome-icon flag, ignored elsewhere. A relative `icon_path` resolves against the app directory. |
| `lumen::unregister_tray(id: string)` | Remove a tray icon. |
| `lumen::register_hotkey(name: string, accelerator: string)` | Register a global hotkey (`"CommandOrControl+S"`, `"Alt+Space"`, `"F11"`); fires `on_hotkey(name)`. |
| `lumen::unregister_hotkey(name: string)` | Remove a global hotkey. |
| `lumen::open_url(url: string)` | Open `url` with the default browser, or the mail client for `mailto:`. |
| `lumen::open_path(path: string)` | Open `path` with the platform's default application. Relative paths resolve against the app directory. |
| `lumen::reveal_path(path: string)` | Show `path` in the platform's file manager. |
| `lumen::keep_awake(name: string, reason: string)` | Hold off the screensaver and system sleep under `name`. Repeating a live name replaces its request. |
| `lumen::allow_sleep(name: string)` | Release the inhibit registered under `name`. |
| `lumen::add_recent_file(path: string, label: string)` | Record `path` as recently opened. An empty `label` derives one from the path's file name. |
| `lumen::list_recent_files(tag: string)` | Request the recent-files list; fires `on_recent_files(tag, paths)` with paths joined by `\|`, most recent first. |
| `lumen::clear_recent_files()` | Remove every entry from the recent-files list. |
| `lumen::set_autostart(on: bool)` | Enable or disable launching this app at login. |
| `lumen::query_autostart(tag: string)` | Request the autostart state; fires `on_autostart_enabled(tag)` or `on_autostart_disabled(tag)`. |
| `lumen::open_menu(id: string)` | Open menu `id` below where it is written, by setting the `__menu_open:id` signal to true. |
| `lumen::open_menu_at(id: string, x: float, y: float)` | Open menu `id` with its top-left corner at `(x, y)` in window coordinates. Near the right or bottom edge it opens to the left of or above the point instead. Pass a `contextmenu` event's client position to open a context menu at the pointer. |
| `lumen::close_menu(id: string)` | Close menu `id`. |
| `lumen::show_popover(id: string)` | Open the [popover](tags.md#popover) `id`, as the DOM's `showPopover()` does. |
| `lumen::hide_popover(id: string)` | Close the popover `id`. |
| `lumen::toggle_popover(id: string)` | Open the popover `id` when it is closed, close it when it is open. |

See [OS integration](../guides/os-integration.md) for the markup these pair with.

A menu's items are elements: `get_by_id` finds one before the menu first
opens, `create("menuitem")` with `append` or `insert_before` adds one, `remove`
takes one out, and `set_attr` changes its `label`, `accel` and `disabled`.

## Styling and theming

| Builtin | Behaviour |
| --- | --- |
| `lumen::set_class(id: string, classes: string)` | Replace the class list on the element with that `id`. |
| `lumen::set_root_class(classes: string)` | Replace the class list on the root element, which drives theme-token selectors. |
| `lumen::set_color_scheme(name: string)` | Switch the color scheme: `"default"` (follow the OS), `"force-light"`, `"force-dark"`, `"prefer-light"`, `"prefer-dark"`. An unknown name is ignored with a warning. |

`lumen::set_class` takes an element id and `Node.set_class` takes none because
it already has the element. They share a name and do the same thing through
different routes: reach for the free function when all you have is an id, and
the method when you are holding a handle.

## Audio

These functions come from the `lumen-audio` runtime module and exist only
when the app declares it under `[dependencies]` in `lumen.toml`; see
[OS integration](../guides/os-integration.md#audio).

| Builtin | Behaviour |
| --- | --- |
| `lumen::audio_play(path: string)` | Load and play the track at `path` (app-relative wav or ogg, resolved through the app's asset sources, so a packed archive and `lumen://app/...` URIs work); resets position to zero. |
| `lumen::audio_pause()` | Pause, holding position. |
| `lumen::audio_resume()` | Resume a paused transport. |
| `lumen::audio_stop()` | Stop and rewind. |
| `lumen::audio_seek(secs: float)` | Seek to `secs`, clamped to the track duration. |
| `lumen::audio_volume(level: float)` | Set output volume in `0.0` to `1.0`. |

The module writes the `audio_position`, `audio_duration`, and `audio_playing`
signals each tick, so markup binds to them directly.

## Networking

```rust
lumen::fetch(url: string, tag: string)
```

Issues an HTTP GET without holding up a tick. A 2xx reply fires `on_fetch(tag, body)`;
a transport failure or non-2xx fires `on_fetch_error(tag, message)`. The reply
is delivered on the tick thread, so a handler may touch signals and the element
tree freely.

```rust
lumen::http(request: any)
```

Issues any HTTP request. The request is a map; only `url` and `tag` are
required. `method` defaults to `GET`, and `body`, `timeout_ms`, and
`credentials` are optional.
Each header rides on a `header:<Name>` key, because a candela map literal holds
one value type:

```rust
lumen::http({
    "method": "POST",
    "url": "https://example.test/items",
    "header:Content-Type": "application/json",
    "body": "{\"title\":\"First\"}",
    "timeout_ms": "2500",
    "tag": "create"
});
```

A request built from `parse_json` or handed in from the host may instead carry a
nested `headers` map and an integer `timeout_ms`; both forms are accepted.

`credentials` says whether a request carries the page's cookies and HTTP
authentication, with the values the browser's `fetch` takes: `"same-origin"`
(the default), `"include"`, or `"omit"`. It matters in a web build, where the
request is the page's own `fetch`; a cross-origin `"include"` also needs the
server to answer with `Access-Control-Allow-Credentials: true`. A desktop app
has no page cookies; with the [`lumen-cookie`](#cookies) module declared,
`"omit"` keeps a request out of its cookie jar, and the other two values let
it in. Any other value is a script error.

Every completed request fires `on_http(tag, response)`, including a 4xx or 5xx.
The response is a map:

| Field | Type | Value |
| --- | --- | --- |
| `ok` | `bool` | True for a 2xx status. |
| `status` | `int` | HTTP status, `0` on a transport failure. |
| `headers` | map | Response headers, names lowercased. |
| `body` | `string` | Response body. |
| `error` | `string` | Transport error text; empty when the request completed. |

```rust
fn on_http(tag: string, response: any) {
    let r = response as {string: any};
    if r["ok"] as bool {
        lumen::signal_set("status", r["body"] as string);
    }
}
```

## Request and response

The readers give back what arrived with the request the document is being
rendered for, and an empty string when there is none to read; a desktop app has
none. The three writers queue an answer that only a server render applies.

| Builtin | Returns | Behaviour |
| --- | --- | --- |
| `lumen::request_header(name: string)` | `string` | The named request header, matched without regard to case. |
| `lumen::request_cookie(name: string)` | `string` | The named request cookie. |
| `lumen::request_body()` | `string` | The request body. |
| `lumen::response_status(status: int)` | | Answer with HTTP status `status`, clamped to 100..=599. |
| `lumen::response_header(name: string, value: string)` | | Set a response header; setting the same name twice replaces the value. |
| `lumen::redirect(location: string)` | | Answer with a redirect to `location`, a path or an absolute URL, instead of a document. |

## Parsing

| Builtin | Returns | Behaviour |
| --- | --- | --- |
| `lumen::parse_json(json: string)` | `any` | Parse JSON into a map, list, or scalar. Null on a parse error. |
| `lumen::parse_markdown(src: string)` | `any` | Parse markdown into a list of block records. |

`parse_json` returns candela values, not text, so numbers stay numbers and
nesting survives:

```rust
let root = lumen::parse_json(body) as {string: any};
let geo = root["geo"] as {string: any};
let city = geo["city_name"] as string;
```

candela's own `json::parse`, from `import "std/json";`, parses JSON too, into
the same values. The two differ on malformed input: `json::parse` raises a
runtime error, which ends the handler unless a `try` catches it, while
`lumen::parse_json` returns null. Text from outside the app, such as a response
body, is simpler to read with `lumen::parse_json` and a null check.

A `parse_markdown` block record carries `id`, `kind`, `level`, `text`, and
`lang`. `kind` is `h`, `p`, `code`, `li`, or `hr`; `level` is the heading depth
and `0` elsewhere; `lang` is the code fence's language and empty elsewhere.
Feed the list straight to an array signal to render a document with `<for>`.
Inline emphasis keeps its markdown delimiters in `text`, since a label renders
plain text.

## Translation

| Builtin | Returns | Behaviour |
| --- | --- | --- |
| `lumen::t(key: string)` | `string` | The active locale's string for `key`, or `key` itself when untranslated. |
| `lumen::tr(key: string)` | `string` | Alias for `t`. |
| `lumen::set_locale(tag: string)` | `null` | Switch the app to the BCP-47 locale `tag`. Marked text, placeholders, tooltip bodies, `format` output and the base writing direction follow on the same tick. A locale with no catalogue falls back to the authored text; a tag that is not BCP-47 is logged and ignored. |
| `lumen::locale()` | `string` | The BCP-47 tag of the locale the app is running in, including the one it started in when no script has switched it. |

See [Translation and formatting](../guides/i18n.md) for the catalogue format.

## Formatting

| Builtin | Returns | Behaviour |
| --- | --- | --- |
| `lumen::format_number(n: float)` | `string` | `n` written the way the active locale writes numbers. |
| `lumen::format_currency(amount: float, currency: string)` | `string` | `amount` as money in the ISO-4217 code `currency`, positioned and rounded the way the locale and the currency ask for. |
| `lumen::format_date(iso: string)` | `string` | The date in `iso` (`YYYY-MM-DD`, time optional) written for the locale. |
| `lumen::format_time(iso: string)` | `string` | The time in `iso` (`YYYY-MM-DDTHH:MM[:SS]`) written for the locale. |
| `lumen::format_datetime(iso: string)` | `string` | Date and time from `iso` written for the locale. |
| `lumen::format_relative(seconds: int)` | `string` | `seconds` from now as the locale says it: `-7200` is `2 hours ago`. |

A trailing zone on a timestamp (`Z`, `+02:00`) is read and dropped; nothing is
converted between time zones. A value the call cannot read comes back as it was
given, the way `t` returns an untranslated key.

See [Translation and formatting](../guides/i18n.md) for the markup attribute
that formats an element's text.

## Canvas

These functions come from the `lumen-canvas` runtime module and exist only
when the app declares it under `[dependencies]` in `lumen.toml`:

```toml
[dependencies]
lumen-canvas = { bundled = true }
```

They live in their own `canvas` namespace, so no `import` line reaches
them: a compile declares the namespace from the module's web half, and a run
binds it to what the module registered.

A web build answers the same declaration with the module's web half, which
offers every function below with the same signature and draws with the
browser's Canvas 2D. What a script draws in one turn reaches the canvas
together, after the script returns, and the canvas's bitmap follows the
screen's pixel density. `buffer_load_png` and `buffer_save_png` name files,
which a page does not have, so there they answer 0 and false with a console
warning; load an image into a page with the [`js` module](#javascript).

Every call names a canvas by the `id` on its [`<canvas>`](tags.md#canvas)
element. Colours are components in 0..1, angles are radians, and coordinates
are canvas units, which are scaled onto the element's box whenever layout
gives it one the declaration did not ask for.

| Builtin | Returns | Behaviour |
| --- | --- | --- |
| `canvas::width(id: string)` | `int` | The drawing width, in canvas units. |
| `canvas::height(id: string)` | `int` | The drawing height, in canvas units. |
| `canvas::resize(id: string, width: float, height: float)` | | Set the drawing space. This empties the canvas, as writing `width` on an HTML canvas does. |
| `canvas::clear(id: string)` | | Erase everything the canvas holds. |
| `canvas::begin_path(id: string)` | | Start a new path. |
| `canvas::move_to(id: string, x: float, y: float)` | | Start a subpath at a point. |
| `canvas::line_to(id: string, x: float, y: float)` | | Straight segment to a point. |
| `canvas::quad_to(id: string, cx: float, cy: float, x: float, y: float)` | | Quadratic segment through one control point. |
| `canvas::bezier_to(id: string, c1x: float, c1y: float, c2x: float, c2y: float, x: float, y: float)` | | Cubic segment through two control points. |
| `canvas::arc(id: string, x: float, y: float, radius: float, start: float, end: float)` | | Circular arc, angles in radians, joined to the current subpath. |
| `canvas::rect(id: string, x: float, y: float, width: float, height: float)` | | Add a closed rectangle to the path. |
| `canvas::close_path(id: string)` | | Close the current subpath back to its start. |
| `canvas::fill(id: string)` | | Fill the current path. |
| `canvas::fill_evenodd(id: string)` | | Fill the current path under the even-odd rule, so a region inside it twice is a hole: `fill("evenodd")` on the web. |
| `canvas::clip(id: string)` | | Intersect the clip with the current path. Every later draw shows only inside it, until a `restore` (or `clear`, or `resize`) widens it again. |
| `canvas::clip_evenodd(id: string)` | | The same under the even-odd rule. |
| `canvas::stroke(id: string)` | | Stroke the current path. |
| `canvas::fill_rect(id: string, x: float, y: float, width: float, height: float)` | | Fill one rectangle, leaving the path alone. |
| `canvas::stroke_rect(id: string, x: float, y: float, width: float, height: float)` | | Stroke one rectangle, leaving the path alone. |
| `canvas::clear_rect(id: string, x: float, y: float, width: float, height: float)` | | Make a rectangle transparent, through the transform and the clip. The alpha and the composite operation do not apply, and the path and state are kept. |
| `canvas::set_fill_rgba(id: string, r: float, g: float, b: float, a: float)` | | Set the fill colour from four components. |
| `canvas::set_fill_style(id: string, color: string)` | `bool` | Set the fill colour from CSS text (`#rgb`, `#rrggbbaa`, `rgb()`, `rgba()`, the CSS level 1 names, `transparent`). `false` when the text is none of those, and the colour is left alone. |
| `canvas::set_stroke_rgba(id: string, r: float, g: float, b: float, a: float)` | | Set the stroke colour from four components. |
| `canvas::set_stroke_style(id: string, color: string)` | `bool` | Set the stroke colour from CSS text, on the same terms. |
| `canvas::set_line_width(id: string, width: float)` | | Stroke width, in canvas units. |
| `canvas::set_line_cap(id: string, cap: string)` | `bool` | `butt`, `round`, or `square`. |
| `canvas::set_line_join(id: string, join: string)` | `bool` | `miter`, `round`, or `bevel`. |
| `canvas::set_global_alpha(id: string, alpha: float)` | | Multiply every later draw by this alpha. |
| `canvas::set_image_smoothing(id: string, enabled: bool)` | | Whether a buffer drawn at another size is smoothed. On by default, as on the web; off samples the nearest pixel, which keeps zoomed pixel art sharp. |
| `canvas::set_global_composite_operation(id: string, operation: string)` | `bool` | How later draws combine with what the canvas holds, by the HTML canvas's `globalCompositeOperation` names: `source-over` (the default), `source-in`, `source-out`, `source-atop`, `destination-over`, `destination-in`, `destination-out`, `destination-atop`, `lighter`, `copy`, `xor`, `multiply`, `screen`, `overlay`, `darken`, `lighten`, `color-dodge`, `color-burn`, `hard-light`, `soft-light`, `difference`, `exclusion`, `hue`, `saturation`, `color`, `luminosity`. `false` for any other name. |
| `canvas::save(id: string)` | | Push the drawing state: colours, line style, alpha, image smoothing, composite operation, clip, transform. |
| `canvas::restore(id: string)` | | Pop it. Popping past the bottom leaves the state alone. |
| `canvas::translate(id: string, x: float, y: float)` | | Move the origin. |
| `canvas::rotate(id: string, radians: float)` | | Rotate the transform. |
| `canvas::scale(id: string, x: float, y: float)` | | Scale the transform. |
| `canvas::reset_transform(id: string)` | | Drop back to the identity. |
| `canvas::set_transform(id: string, a: float, b: float, c: float, d: float, e: float, f: float)` | | Replace the transform outright. |
| `canvas::set_font(id: string, font: string)` | `bool` | `"[weight] <size>px [family]"`, as in `"bold 16px Inter"`. The size is required; `false` when it is missing. |
| `canvas::fill_text(id: string, text: string, x: float, y: float)` | | Draw text in the fill colour, with `(x, y)` on the alphabetic baseline, shaped with the app's own fonts. |

A path is stored in canvas units and placed by the transform at the moment it
is filled or stroked, so changing the transform between building a path and
filling it moves the result. The HTML canvas bakes the transform into each
segment as it is added; this is the one place the two differ.

A composite operation works on the canvas's own pixels, never on the page
behind the element: `destination-out` makes the canvas transparent where it
draws, and the page shows through. The operators that also clear what the
draw does not cover (`copy`, `source-in`, `source-out`, `destination-in`,
`destination-atop`) clear the whole canvas, or the whole clip when one is
set. On the GPU renderer, under a clip, they also clear a band up to 16
pixels wide just outside the clip's edge; the CPU renderer and a page clear
the clip exactly.

### Pixel buffers

Buffers are plain CPU pixels a script creates, edits, loads from a PNG, saves
to one, draws onto a canvas, and reads a canvas into. A pixel is one packed
`0xRRGGBBAA` integer with straight (not premultiplied) alpha, so what a script
writes is what it reads back.

| Builtin | Returns | Behaviour |
| --- | --- | --- |
| `canvas::buffer_new(width: int, height: int)` | `int` | A new transparent buffer; `0` when it was refused, with the reason on stderr. |
| `canvas::buffer_free(buffer: int)` | `bool` | Release a buffer. `false` when the handle names none. |
| `canvas::buffer_width(buffer: int)` | `int` | Its width, or `0`. |
| `canvas::buffer_height(buffer: int)` | `int` | Its height, or `0`. |
| `canvas::buffer_resize(buffer: int, width: int, height: int)` | `bool` | Change its size, keeping the pixels both sizes share at the top left; new area is transparent. `false` when the handle names none or the size is over the cap. |
| `canvas::buffer_get_pixel(buffer: int, x: int, y: int)` | `int` | One pixel as `0xRRGGBBAA`. A pixel outside the buffer reads `0`. |
| `canvas::buffer_set_pixel(buffer: int, x: int, y: int, rgba: int)` | | Write one pixel. Outside the buffer, nothing happens. |
| `canvas::buffer_get_region(buffer: int, x: int, y: int, width: int, height: int)` | `int[]` | A rectangle of pixels, row-major. Pixels off the edge read `0`, so the result is always the size that was asked for. |
| `canvas::buffer_put_region(buffer: int, x: int, y: int, width: int, height: int, pixels: int[])` | | Write a rectangle back. A short array is a partial write. |
| `canvas::buffer_fill_rect(buffer: int, x: int, y: int, width: int, height: int, rgba: int)` | | Fill a rectangle with one colour. |
| `canvas::buffer_load_png(path: string)` | `int` | Decode a PNG into a new buffer; `0` when it could not be read. The path resolves against the app directory. |
| `canvas::buffer_save_png(buffer: int, path: string)` | `bool` | Write a buffer out as a PNG. |
| `canvas::get_image_data(id: string, x: int, y: int, width: int, height: int)` | `int` | Read a region of the canvas, as composed, into a new buffer: `getImageData` on the web. One canvas unit is one pixel. `0` when the buffer was refused. See below for when it is filled. |
| `canvas::draw_buffer(id: string, buffer: int, x: float, y: float)` | | Draw a buffer onto a canvas at its own size. |
| `canvas::draw_buffer_scaled(id: string, buffer: int, x: float, y: float, width: float, height: float)` | | Draw a buffer stretched into a box. |

A draw takes the buffer's pixels at the call, as `drawImage` does on the web: a
write after it, even in the same handler, changes the buffer and not what was
drawn. To show a write, draw the buffer again. Drawing a buffer that has not
changed costs no upload, and drawing one after a write uploads only the area
the write touched, so redrawing a large buffer every frame stays cheap.

A read sees every call made on the canvas before it and none after. On the
desktop it is answered when the canvas next encodes, after the handler that
asked returns, so the buffer is transparent until the next handler; a read in
`on_ready`, before the first frame, waits for that frame. A page answers it
at once. A read rasterizes the canvas again on the app's renderer, which on a
GPU means a render and a copy back, so reading every frame costs a second
render every frame.

Three settings bound what one call may ask for, from the module's `config`
table: `region_cap` (pixels in one region call), `buffer_pixel_cap` (pixels in
one buffer), and `buffer_count_cap` (buffers at once). A call over a cap
answers empty or `0` and says why on stderr.

Refusals never raise. An unknown canvas id keeps the drawing, in case the
element has not been mounted yet, and reports once if no element ever matches;
an unknown buffer handle reads as an empty buffer. See
[`<canvas>`](tags.md#canvas) for the element, its sizing, and what is not
implemented yet.

## Surfaces

These functions come from the `lumen-surface` runtime module and exist only
when the app declares it under `[dependencies]` in `lumen.toml`:

```toml
[dependencies]
lumen-surface = { bundled = true }
```

They live in the `surface` namespace and name a `<surface>` element by its
`id`. A web build answers them from the module's web half, as a surface with
no producer would.

| Function | Returns | Behaviour |
| --- | --- | --- |
| `surface::endpoint(id: string)` | `string` | The endpoint string a producer connects with. Hand it to the producer, by the `LUMEN_SURFACE` environment variable by convention. Empty when no surface has the id. |
| `surface::state(id: string)` | `string` | `waiting`, `live`, `stalled`, `lost` or `unsupported`. |
| `surface::frame_info(id: string)` | `{string: any}` | The frame on screen: `frame`, `width`, `height`, `generation`, `input_seq`, `meta_len`. Empty before the first frame. |
| `surface::frame_meta(id: string)` | `int[]` | The producer's bytes about the frame on screen, such as the camera it drew it with. |
| `surface::to_texture(id: string, x: float, y: float)` | `float[]` | Where the window position `(x, y)` lands in the frame, in frame pixels: `[x, y]`. Undoes the element's drawn box, its `object-fit` and the device pixel ratio. Empty before the first frame and on the web. |
| `surface::request_frame(id: string)` | | Ask a paced producer for a frame now, so a still scene shows an edit. |
| `surface::send(id: string, message: string)` | `bool` | Send a message to the producer's application; `false` when none is connected. |
| `surface::disconnect(id: string)` | | End the session with the producer. The surface keeps listening for another. |

```rust
fn on_ready() {
    let endpoint = surface::endpoint("scene");
    process::start("./game", [], "game",
        process::StartOptions { env: {"LUMEN_SURFACE": endpoint}, .. });
}
```

What the producer sends back arrives as events on the element:
`surfacemessage` carries a message in its detail (`text`, and the raw
`bytes`). See [`<surface>`](tags.md#surface) for the element and its events,
and [Showing another renderer's frames](../guides/surfaces.md) for the whole
picture.

## Commands

These functions come from the `lumen-commands` runtime module and exist only
when the app declares it under `[dependencies]` in `lumen.toml`:

```toml
[dependencies]
lumen-commands = { bundled = true }
```

They name a command by its `id`, whether a
[`<command>`](tags.md#commands-command-and-command-palette) declared it or a
script registered it. Whatever runs a command raises `command` on the
document, with `id` in its detail; a binding that changes raises `keyschange`
there with `id` and `keys`. See
[Commands and shortcuts](../guides/os-integration.md#commands-and-shortcuts).

| Function | Returns | Behaviour |
| --- | --- | --- |
| `commands::register(id: string, label: string, keys: string)` | `bool` | Add a command made at run time, or replace the one with the same id. `keys` is a chord such as `Ctrl+Shift+P`, a comma-separated list of them, or empty. `false` when the id is empty or a chord does not read. |
| `commands::unregister(id: string)` | `bool` | Remove the command. `false` when no command has the id. |
| `commands::run(id: string)` | `bool` | Run the command: a `command` event on the document carries its id. `false` when no command has the id or it is disabled. |
| `commands::set_enabled(id: string, enabled: bool)` | `bool` | Turn the command on or off. A disabled command does not run, shows greyed out in its menu items, and is left out of the palette. |
| `commands::keys(id: string)` | `string` | The chords that run the command now, comma-separated, in the form `bind` reads back. |
| `commands::bind(id: string, keys: string)` | `bool` | Bind the command to `keys` in place of what it had; `""` unbinds it. A chord another command has moves to this one. Kept between runs unless the module's `persist` is `none`. |
| `commands::reset(id: string)` | `bool` | Give the command its declared keys back. `false` when the user had not bound it. |
| `commands::record(id: string)` | `bool` | Bind the next chord the user presses to the command, as `bind` does; Escape cancels. `keyschange` on the document tells when it is done. |
| `commands::open_palette()` | nothing | Open the command palette. |

```rust
fn on_command(ev: int) {
    let detail = lumen::event_detail(ev) as {string: any};
    if detail["id"] as string == "file.save" { save(); }
}
fn on_ready() {
    lumen::event_on(lumen::node_document(), "command", "on_command");
    commands::register("view.zoom_in", "Zoom in", "CommandOrControl+Plus");
}
```

## Docks and windows

These functions come from the `lumen-dock` runtime module and exist only
when the app declares it under `[dependencies]` in `lumen.toml`:

```toml
[dependencies]
lumen-dock = { bundled = true }
```

They name a [`<dock-panel>`](tags.md#dock-and-its-panels) by its `id`.
Every window but the main one is a panel in a window of its own, so these
also open, place and close the app's other windows. A call naming a panel the
module does not know does nothing and answers `false`, with one line on
stderr.

| Function | Returns | Behaviour |
| --- | --- | --- |
| `dock::show(panel: string)` | `bool` | Bring the panel into view where it was hidden from, else where its `place` puts it, and make it its stack's showing tab. A panel outside any dock, or one that does not dock, opens in a window of its own. |
| `dock::hide(panel: string)` | `bool` | Take the panel out of view, remembering where it was. Its content stays mounted. |
| `dock::toggle(panel: string)` | `bool` | Hide the panel if it is shown, else show it; a pinned panel slides out and back in. Whether it is shown afterwards. |
| `dock::focus(panel: string)` | `bool` | Show the panel and move keyboard focus into it: to the element last focused there, else its first focusable element, else its tab. Raises its window. |
| `dock::activate(panel: string)` | `bool` | Make the panel its stack's showing tab. |
| `dock::close(panel: string)` | `bool` | Close the panel without asking: hide it, or remove its element when it has `destroy-on-close`. |
| `dock::move(panel: string, target: string, zone: string)` | `bool` | Move the panel beside `target`, a panel or a dock id. `zone` is `tab` (into the target's stack, or the dock's center stack) or `left`, `right`, `top`, `bottom` (a new stack on that side of the target's stack, or along that edge of the dock). |
| `dock::detach(panel: string)` | `bool` | Pop the panel out into a window of its own, over the place it has on screen. |
| `dock::detach_group(panel: string)` | `bool` | Pop the panel's whole stack out into a window of its own. |
| `dock::float(panel: string, x: float, y: float, w: float, h: float)` | `bool` | Float the panel over its dock at `x`, `y` from the dock's top-left corner, `w` by `h` pixels, in a group of its own; a panel already alone in a float moves there. `false` when it does not float (`floatable="false"`) or does not dock. |
| `dock::pin(panel: string, edge: string)` | `bool` | Pin the panel to an edge of its dock, `left`, `right`, `top` or `bottom`: it shows as a button along that edge that slides it out over the dock. `dock::show` slides it out too. |
| `dock::attach(panel: string)` | `bool` | Dock the panel back to where it came from: from its window, its float, or the edge it is pinned to. `false` when it is in a dock already, or does not dock. |
| `dock::window_of(panel: string)` | `int` | `0` for the main window, the window's number for a window of its own, `-1` when the panel is not shown. |
| `dock::windows()` | `int[]` | The numbers of the windows of their own that hold panels. |
| `dock::collapse(panel: string, collapsed: bool)` | `bool` | Collapse the panel's stack to its header, or expand it. |
| `dock::maximize(panel: string)` | `bool` | Fill the panel's dock with its stack. `false` when the panel is not in a dock. |
| `dock::restore_maximized(dock: string)` | `bool` | Give the dock its whole layout back. `false` when nothing in it was maximized. |
| `dock::panels()` | `string[]` | Every panel id the module knows, shown or not. |
| `dock::is_shown(panel: string)` | `bool` | Whether the panel is in view: in a dock, floating, in a window of its own, or slid out of its edge. |
| `dock::save()` | `string` | The whole arrangement as JSON, for `dock::restore` in this run or another. |
| `dock::restore(layout: string)` | `bool` | Arrange everything as a saved layout says. `false`, with a `layouterror` event, for a layout of another format or `layout-version`, or a broken one. |
| `dock::layouts()` | `string[]` | The named layouts: the markup's `<dock-layout>`s and the user's own. |
| `dock::save_layout(name: string)` | `bool` | Keep the arrangement as the named layout `name`. |
| `dock::apply_layout(name: string)` | `bool` | Arrange everything as the named layout says. Panels it does not name keep their place. |
| `dock::delete_layout(name: string)` | `bool` | Delete a layout the user saved. |
| `dock::reset()` | `bool` | Go back to the named layout the arrangement came from, else to the markup's. |
| `dock::forget(panel: string)` | `bool` | Drop everything remembered about a panel: its place and what a restore would ask the app to recreate. |

```rust
fn on_click(id: string) {
    if id == "pop-out" { dock::detach("inspector"); }
    if id == "layout-focus" { dock::apply_layout("Focus"); }
}
```

The dock tells the app what changed with events on the panels and the
dock (`panelshow`, `panelclose`, `panelmove`, `layoutchange` and the rest)
and the `dock.active`, `dock.layout` and `dock.shown.<panel>` signals; see
[`<dock>`](tags.md#dock-and-its-panels) for each, and
[Docks and windows](../guides/docks.md) for the whole picture.

## Filesystem

These functions come from the `lumen-fs` runtime module and exist only when
the app declares it under `[dependencies]` in `lumen.toml`:

```toml
[dependencies]
lumen-fs = { bundled = true }
```

They live in their own `files` namespace, so no `import` line reaches them:
the host declares the namespace from what the module registered.

| Builtin | Returns | Behaviour |
| --- | --- | --- |
| `files::exists(path: string)` | `bool` | Whether anything exists at `path`. Symlinks are followed. |
| `files::is_dir(path: string)` | `bool` | Whether `path` is a directory that exists. |
| `files::list(path: string)` | `string[]` | The entry names directly inside `path`, sorted. Names, not paths, and one level deep. A directory that cannot be read gives an empty array. |
| `files::mkdir(path: string)` | `bool` | Create `path` and every directory above it. A directory already there is success. |
| `files::remove(path: string)` | `bool` | Remove one file, or one directory that is already empty. A directory holding anything is refused; a path that is not there answers `false`. |
| `files::copy(src: string, dest: string)` | `bool` | Copy one file, creating the directories `dest` sits under. A directory source is refused. |
| `files::read(path: string)` | `string` | The utf-8 contents of `path`, or an empty string when it is not there. |
| `files::write(path: string, contents: string)` | `bool` | Write `contents` to `path`. The write is atomic (temp file + rename), so a reader never sees a truncated file. |
| `files::read_bytes(path: string)` | `int[]` | The bytes of `path` as integers of 0 to 255. A missing file, or one past the cap, gives an empty array. |
| `files::write_bytes(path: string, bytes: int[])` | `bool` | Write an array of 0-to-255 integers as raw bytes, atomically. A value outside that range refuses the whole write. |
| `files::digest(path: string, algo: string)` | `string` | The digest of the file at `path` as lowercase hex, where `algo` is `"md5"`, `"sha1"` or `"sha256"`. A missing file gives an empty string; any other `algo` is refused. |
| `files::data_dir()` | `string` | The directory this app saves data in, created when missing. |

candela ships a filesystem library of its own under `fs`, which is a
different surface: it resolves a path against the process working directory
and raises on failure. The module's `files` functions resolve against the app
and report instead.

A relative path names a file the app ships, so it reads the same wherever the
app was started from; an absolute path is left alone. Saved state goes under
`files::data_dir()` instead, because the app directory is read-only once the
app is installed:

```rust
files::write(files::data_dir() + "/session.json", state);
```

`data_dir()` follows the platform convention for user data (`$XDG_DATA_HOME`,
else `~/.local/share`, on Linux; `~/Library/Application Support` on macOS;
`%APPDATA%` on Windows) and names one directory per app from
[`[app] id`](lumen-toml.md), so two apps on a machine keep their saves apart.

A call that cannot do what it was asked answers `false` or an empty value and
prints one `lumen-fs:` line on stderr, so a script branches on the value it
got back. Two cases stay silent, because probing for state that has not been
saved yet is ordinary: reading a file that is not there, and removing one.

`files::digest` reads the file through in pieces on the calling thread, so
its size is not capped but the script waits while a large file hashes. md5
and sha1 are for ids and checksums, such as checking a download against a
published sum, not for security.

`files::read_bytes` reads up to 8 MiB by default. Raise or lower it with the
module's `read_bytes_cap` setting, in bytes, between 1 KiB and 256 MiB:

```toml
[dependencies]
lumen-fs = { bundled = true, config = { read_bytes_cap = 33554432 } }
```

On Windows nothing loads a module beside the executable, so this surface
exists only in a
[`lumenc package --static`](../guides/packaging.md#one-self-contained-executable)
build, which compiles the declared modules in.

## Archives

These functions come from the `lumen-archive` runtime module and exist only
when the app declares it under `[dependencies]` in `lumen.toml`:

```toml
[dependencies]
lumen-archive = { bundled = true }
```

They live in their own `archive` namespace, so no `import` line reaches them:
the host declares the namespace from what the module registered.

| Builtin | Returns | Behaviour |
| --- | --- | --- |
| `archive::extract(src: string, dest: string, tag: string, opts: archive::ExtractOptions)` | `bool` | Unpack the archive at `src` into the directory `dest`, creating it. `true` when the job was taken; `false` when it was not, which also fires `archive_error`. |

Both paths resolve against the app directory, and the extraction runs off the
tick loop, so the call answers before any bytes are read. The outcome arrives
as an event keyed by `tag`:

| Event | Handler | Arguments |
| --- | --- | --- |
| `archive_done` | `on_archive_done` | `tag: string`, `dest: string` (the resolved destination), `count: int` (files written) |
| `archive_error` | `on_archive_error` | `tag: string`, `message: string` |

`lumen::on("archive_done", tag, fn_name)` registers a handler for one job and
wins over the fallback, the same as any other event.

```rust
fn on_start() {
    archive::extract("themes.zip", "themes", "themes", archive::ExtractOptions::default());
}

fn on_archive_done(tag: string, dest: string, count: int) {
    signal<int>("files").set(count);
}

fn on_archive_error(tag: string, message: string) {
    lumen::signal_set("status", message);
}
```

`opts` is an `archive::ExtractOptions`, a struct the module declares with a
default for every field. Pass `archive::ExtractOptions::default()` to keep every
file, or name the files to keep with `include`:

```rust
archive::extract("natives.jar", "natives", "natives",
    archive::ExtractOptions { include: ["*.so", "*.dll", "*.dylib"] });
```

| Field | Type | Default | Behaviour |
| --- | --- | --- | --- |
| `include` | `string[]` | empty | Glob patterns for the files to write. Empty writes every file. |

`*` and `?` match inside one path segment and `**` matches any number of
segments. A pattern without a `/` is matched against the file name at any
depth, so `*.so` keeps `linux/x64/liblwjgl.so`; a pattern with one is matched
against the whole path inside the archive. Only the directories the kept files
need are created. Every entry still passes the path checks below, so a hostile
entry fails the extraction even when the filter would have dropped it.
`count` is the files written.

zip, tar, and gzip-compressed tar are read. The container is taken from the
file's leading bytes, so an archive saved under a name that disagrees with its
contents still unpacks; the extension decides only when the bytes say nothing.

What an archive may write is settled before anything is written. An entry
naming an absolute path, climbing out with `..`, carrying a Windows drive or
UNC prefix, or resolving outside `dest` ends the whole extraction with an
`archive_error` naming it, rather than being passed over. Entries written
before the refused one stay on disk, so a destination that took a failed
extraction is one to discard rather than keep using. Symbolic and hard links
are skipped, because a link inside the destination can point outside it once
extraction is over; `count` is the files written, so it leaves them out.
A zip entry holding more bytes than its headers declare ends the extraction
the same way, before any of its bytes are written.
Existing files are overwritten and missing parent directories are created.

Four extractions run at once by default; a fifth is refused until one
finishes, as is a second job under a tag already running. Change the limit
with the module's `max_concurrent` setting:

```toml
[dependencies]
lumen-archive = { bundled = true, config = { max_concurrent = 2 } }
```

Stripping leading path components, per-entry progress, listing an archive
without unpacking it, and writing an archive are not part of this surface.

On Windows nothing loads a module beside the executable, so this surface
exists only in a
[`lumenc package --static`](../guides/packaging.md#one-self-contained-executable)
build, which compiles the declared modules in.

## Downloads

This function comes from the `lumen-download` runtime module and exists only
when the app declares it under `[dependencies]` in `lumen.toml`:

```toml
[dependencies]
lumen-download = { bundled = true }
```

It lives in its own `download` namespace, so no `import` line reaches it: the
host declares the namespace from what the module registered.

| Builtin | Returns | Behaviour |
| --- | --- | --- |
| `download::to_file(url: string, path: string, tag: string, checksum: string)` | `bool` | Start downloading `url` to `path`, reporting under `tag`. True once the transfer is running, false when the call was refused. |
| `download::cancel(tag: string)` | `bool` | Cancel the download running under `tag`. False when nothing runs under it. |

Every argument is required, which is what keeps the call typed; there is no
shorter form that omits the checksum. `checksum` is `sha256:` followed by 64
hex digits, `sha1:` followed by 40, a bare hex string of either length, or an
empty string to check nothing; neither the prefix nor the digits are case
sensitive. Any other spelling fails the call. sha1 is accepted because it is
what most package and artifact registries publish, and the digest here checks
a file against a corrupt transfer rather than standing in for a signature.

The call answers as soon as the transfer starts, and the transfer reports
through three handlers keyed by the tag it was given:

| Handler | Arguments |
| --- | --- |
| `on_download_progress(tag: string, received: int, total: int)` | Download tag, bytes so far, the size the server declared or `-1`. |
| `on_download_done(tag: string, path: string)` | Download tag, the path the file was written to. |
| `on_download_error(tag: string, message: string)` | Download tag, error text. |

A per-tag `on("download_done", tag, handler)` registration wins over the
fallback, the same routing every event gets.

Every refusal arrives as `download_error` under the tag the call named, and
the call itself answers false.

`download::cancel(tag)` stops a running transfer, however quiet its server has gone,
removes the partial file, and leaves the destination as it was. The tag and its
`max_concurrent` slot are free as soon as the call returns, so the next
`download::to_file` under the same tag starts at once, and the cancel arrives as the
tag's last event: `download_error` with the message `cancelled`, which a
handler can compare against to tell a cancel from a failure. A transfer that
has already finished is not cancelled; its own outcome is reported and the call
answers false.

```rust
fn on_start() {
    download::to_file("https://example.com/pack.zip", "cache/pack.zip", "pack", "");
}

fn on_download_progress(tag: string, received: int, total: int) {
    if total > 0 {
        signal<int>("pack_progress").set(received * 100 / total);
    }
}

fn on_download_done(tag: string, path: string) {
    lumen::signal_set("pack_path", path);
}

fn on_download_error(tag: string, message: string) {
    lumen::print("pack failed: " + message);
}
```

A relative `path` names a file beside the app and an absolute one is left
alone, the way every app path resolves; directories that do not exist yet are
created on the way. The bytes land in a sibling temp file and are renamed into
place only once the body has finished and the checksum has verified, so the
destination never holds a half file and a failed transfer never replaces what
was already there.

Progress is reported at most ten times a second per tag, so a handler that
writes a signal cannot become the transfer's bottleneck, and once more with the
final count just before the done handler runs.

A reply that is not 2xx fails the download, which is where this parts company
with `lumen::fetch`: `fetch` hands a script whatever came back so it can branch
on the status, and a download that did not get the file has nothing to write.

Redirects are followed, up to ten in a chain, and an `https` URL is verified
against the bundled web-PKI roots.

Three settings, all optional:

| Key | Default | Meaning |
| --- | --- | --- |
| `timeout_ms` | none | How long the transfer waits on a server that has gone quiet: for name resolution, for the connection, for the response headers, and then for each next piece of the body. A body that keeps arriving is never cut off, however long it takes; one that stops for longer than this fails the download. Unset, a stalled server is waited on forever. |
| `max_bytes` | none | The largest body accepted. Anything past it fails and writes nothing. |
| `max_concurrent` | `4` | How many transfers run at once, from 1 to 64. A call past the limit fails. |

```toml
[dependencies]
lumen-download = { bundled = true, config = { timeout_ms = 15000, max_concurrent = 2 } }
```

One tag means one download: a call naming a tag that is already downloading is
refused rather than replacing the transfer under way, because both would report
under the same key. A call with no tag has nowhere to report, so it answers
false and prints one `lumen-download:` line on stderr.

On Windows nothing loads a module beside the executable, so this surface
exists only in a
[`lumenc package --static`](../guides/packaging.md#one-self-contained-executable)
build, which compiles the declared modules in.

## Processes

These functions come from the `lumen-process` runtime module and exist only
when the app declares it under `[dependencies]` in `lumen.toml`:

```toml
[dependencies]
lumen-process = { bundled = true }
```

They live in their own `process` namespace, so no `import` line reaches them:
the host declares the namespace from what the module registered.

| Builtin | Returns | Behaviour |
| --- | --- | --- |
| `process::start(cmd: string, args: string[], tag: string, opts: process::StartOptions)` | `bool` | Start `cmd` with the argument list `args`, reporting under `tag`. `true` once the program is running. |
| `process::stop(tag: string)` | `bool` | End the program running under `tag`. `false` when nothing runs under it. |

A `cmd` with a path separator in it names a program the app
ships and resolves against the app directory; a bare `cmd` is looked up on
`PATH`. The child reads end of file from its input and has both its output
streams captured.

`opts` is a `process::StartOptions`, a struct the module declares with a
default for every field. Set the fields you want and end the literal with a
bare `..` to take the rest from the defaults, or pass
`process::StartOptions::default()` for all of them:

```rust
process::start("java", ["-jar", "game.jar"], "game",
    process::StartOptions { cwd: "instances/a", .. });
process::start("git", ["status"], "git", process::StartOptions::default());
```

| Field | Type | Default | Behaviour |
| --- | --- | --- | --- |
| `cwd` | `string` | `""` | The directory the child starts in, relative to the app directory. Empty is the app directory. |
| `env` | `{string: string}` | empty | Variables laid over the environment the child inherits. |
| `end_at_exit` | `bool` | `false` | End the child when the app exits. |

The call answers as soon as the program is running. Everything after that
arrives as an event carrying the tag, so one handler serves several children:

| Event | Fallback handler |
| --- | --- |
| `process_stdout` | `on_process_stdout(tag: string, line: string)` |
| `process_stderr` | `on_process_stderr(tag: string, line: string)` |
| `process_exit` | `on_process_exit(tag: string, code: int)` |

A per-child `lumen::on("process_exit", tag, handler)` registration wins over
the fallback, like every other event.

`process_exit` is always the last event for a tag. Its `code` is the program's
own exit code, 128 plus the signal that killed it on Unix, or `-1` for an
ending the system does not describe.

A line is what the program wrote before a newline; the newline is not part of
it, and the last stretch before the program ends is a line even without one.
Bytes that are not utf-8 are replaced, and a line longer than 64 KiB arrives in
pieces. There is one handler call per line, so a chatty program calls the
handler a lot.

A program that cannot start answers `false` and prints one `lumen-process:`
line on stderr. It fires no event at all, because the tag never named a running
program, so branch on the value the call gave back rather than waiting for an
exit that never comes.

`process::stop(tag)` ends the program running under `tag`: `SIGTERM` first on
Linux and macOS, then a kill if it is still running two seconds later, and an
immediate end on Windows. The programs it started end with it, on every
platform. It answers `false` when nothing runs under the tag, ends every
child when several share it, and the child's `process_exit` still arrives as
the last event. A child started with `end_at_exit` is ended the same way when
the app closes; the app waits for it before it exits. An app that is killed
rather than closed leaves its children running.

There is no way to write to a child's input.

On Windows nothing loads a module beside the executable, so this surface
exists only in a
[`lumenc package --static`](../guides/packaging.md#one-self-contained-executable)
build, which compiles the declared modules in.

## Storage

These functions come from the `lumen-storage` runtime module and exist only
when the app declares it under `[dependencies]` in `lumen.toml`:

```toml
[dependencies]
lumen-storage = { bundled = true }
```

They live in their own `storage` namespace. Text values under text keys, in a
local set that lasts from one run to the next and a session set that lasts as
long as the run. A web build keeps them in the browser's local and session
storage; the desktop keeps the local set in `storage.json` under the app's
data directory, written on every change, and the session set in memory.

| Builtin | Returns | Behaviour |
| --- | --- | --- |
| `storage::get_item(key: string)` | `any` | The stored text, or null. |
| `storage::set_item(key: string, value: string)` | `bool` | Store text; false when it could not be kept: over the browser's quota, or a data directory that cannot be written. |
| `storage::remove_item(key: string)` | | Remove a key. |
| `storage::keys()` | `string[]` | Every key. |
| `storage::clear()` | | Remove everything. |
| `storage::session_get_item(key: string)` | `any` | As `get_item`, in the session set. |
| `storage::session_set_item(key: string, value: string)` | `bool` | As `set_item`, in the session set. |
| `storage::session_remove_item(key: string)` | | As `remove_item`, in the session set. |
| `storage::session_keys()` | `string[]` | As `keys`, in the session set. |
| `storage::session_clear()` | | As `clear`, in the session set. |

In a page, another tab of the same site changing local storage arrives as
`on_storage_change(key, new_value, old_value)`. A value that was removed, or
never there, is null; a `clear` in the other tab arrives with an empty key.
The tab that made the change is not told. A desktop app is one process with
one copy of the file, so there the event does not fire.

## Cookies

These functions come from the `lumen-cookie` runtime module and exist only
when the app declares it under `[dependencies]` in `lumen.toml`:

```toml
[dependencies]
lumen-cookie = { bundled = true }
```

They live in their own `cookie` namespace.

| Builtin | Returns | Behaviour |
| --- | --- | --- |
| `cookie::get(name: string)` | `any` | The cookie's value, or null. |
| `cookie::set(name: string, value: string, options: {string: any})` | `bool` | Set a cookie; false when it was not kept, as a browser does not keep a `secure` cookie on an `http` page. |
| `cookie::remove(name: string, options: {string: any})` | | Remove a cookie. `path` and `domain` have to be the ones it was set with. |
| `cookie::keys()` | `string[]` | The name of every cookie the script can see. |

| Option | Value | Default |
| --- | --- | --- |
| `max_age` | seconds | until the browser closes, or the app exits |
| `path` | text | `/` |
| `domain` | text | the page's host; on the desktop, none |
| `same_site` | `lax`, `strict` or `none` | the browser's |
| `secure` | flag | off |
| `partitioned` | flag | off |

A candela map literal holds one type of value, so every option may be written
as text: `{"max_age": "3600", "secure": "true"}`. An option not in the table
raises, so a misspelled one is not quietly dropped. A cookie a server set
`HttpOnly` is invisible to the script: `get` does not find it and `remove`
cannot reach it.

In a page these are the cookies in `document.cookie`. On the desktop they are
a cookie jar that the app's own requests use: every
[`http()` and `fetch()`](#networking) request carries the cookies whose
domain, path and `secure` flag match its URL, and a `Set-Cookie` in the reply
goes into the jar, with the rules a browser applies. A request with
`"credentials": "omit"` neither sends nor keeps any. A cookie the script sets
goes to the requests of its `domain` and that domain's subdomains; without a
`domain` it stays in the jar for the script alone. Cookies with a `max_age`,
or an expiry a server gave them, are kept in `cookies.json` under the app's
data directory; the rest last as long as the run.

## WebSockets

These functions come from the `lumen-websocket` runtime module and exist only
when the app declares it under `[dependencies]` in `lumen.toml`:

```toml
[dependencies]
lumen-websocket = { bundled = true }
```

They live in their own `ws` namespace. A connection is named by a key the
script picks, and every call and event takes it first. An `http` or `https`
URL connects to the same place over `ws` or `wss`, and in a page a relative
URL connects to the site's own server. On the desktop each connection runs
on a thread of its own, `wss` is TLS against the Mozilla root certificates,
and events arrive on the tick after they happen.

| Builtin | Returns | Behaviour |
| --- | --- | --- |
| `ws::open(key: string, url: string)` | `bool` | Open a connection; false when one under `key` is still connecting or open. |
| `ws::send(key: string, text: string)` | `bool` | Send a text frame; false when the connection is not open. |
| `ws::close(key: string, code: int, reason: string)` | `bool` | Close the connection with a close code, 1000 for a normal close or 3000 to 4999; false when there is none. Another code raises. |
| `ws::state(key: string)` | `string` | `connecting`, `open`, `closing` or `closed`, which is also the answer for a key with no connection. |

| Event | Arguments |
| --- | --- |
| `on_ws_open` | `key` |
| `on_ws_message` | `key`, `text` |
| `on_ws_close` | `key`, `code`, `reason`, `clean` |
| `on_ws_error` | `key`, `message` |

Binary frames are not delivered; one arriving raises `on_ws_error`. A
connection that fails raises `on_ws_error`, then `on_ws_close` with code 1006
and `clean` false.

## JavaScript

These functions come from the `lumen-js` runtime module, declared under
`[dependencies]` in `lumen.toml`:

```toml
[dependencies]
lumen-js = { bundled = true }
```

They live in their own `js` namespace and reach the page's own JavaScript, so
they do something only in a web build. On the desktop each one raises
`js::<function> runs only in a browser`; put a call behind
[`@cfg(web)`](#code-for-one-target) when the desktop build should do
something else.

A path is a dotted walk from the global object: `Math.max` is
`globalThis.Math.max`, and a function found there is called with the object
it was found on as `this`. A path is code, so build it from your own strings,
never from what a visitor typed.

A function that answers later takes a tag after its own arguments and answers
as `on_js_<function>(tag, value)`, or `on_js_<function>_error(tag, reason)`
when it fails.

| Builtin | Returns | Behaviour |
| --- | --- | --- |
| `js::call(path: string, args: any[])` | `any` | Call the function at `path` with `args` and return its result. Raises when it returns a promise; use `call_async`. |
| `js::call_async(path: string, args: any[], tag: string)` | | Call the function at `path` and answer with what its promise resolves to, as `on_js_call_async(tag, value)`. |
| `js::get(path: string)` | `any` | The value at `path`. |
| `js::set(path: string, value: any)` | | Set the value at `path`. |
| `js::load(url: string, tag: string)` | | Import the JavaScript module at `url` and answer with a handle to it, as `on_js_load(tag, handle)`. |
| `js::invoke(handle: int, method: string, args: any[])` | `any` | Call `method` on what `handle` holds. Raises when it returns a promise; use `invoke_async`. |
| `js::invoke_async(handle: int, method: string, args: any[], tag: string)` | | Call `method` on what `handle` holds and answer with its resolved value, as `on_js_invoke_async(tag, value)`. |
| `js::release(handle: int)` | `bool` | Let go of a handle; false when it held nothing. |
| `js::listen(target: string, event: string, key: string)` | `bool` | Turn every `event` on `target` into `on_js_event(key, event)`. `target` is `window`, `document`, or an element id; false when no element has it. Listening again under the same key replaces the listener. |
| `js::unlisten(key: string)` | `bool` | Stop the listener started under `key`; false when there was none. |

`load` resolves a relative URL against the page. It imports from the site's
own origin, and from any URL that starts with a prefix in the `allow` list of
the dependency's `config`; any other URL fails with a reason:

```toml
[dependencies]
lumen-js = { bundled = true, config = { allow = ["https://cdn.jsdelivr.net/npm/"] } }
```

The map `on_js_event` receives holds the event's `type`, and whichever of
`detail`, `key`, `code`, `button`, `clientX`, `clientY`, `deltaX`, `deltaY`,
`value` (the target's) and `target` (the target's id) the event has.

```rust
fn on_ready() {
    js::load("https://cdn.jsdelivr.net/npm/canvas-confetti@1/+esm", "confetti");
}

fn on_js_load(tag: string, handle: int) {
    js::invoke_async(handle, "default", [{"particleCount": 80}], "burst");
}
```

To hand a part of the page to your own JavaScript, write a module with a web
half of your own that declares an [element](web-addons.md#elements): its
`mount` hook receives the element, and a library such as KaTeX or a code
editor draws into it.

## Browser

These functions come from the `lumen-browser` runtime module, declared under
`[dependencies]` in `lumen.toml`:

```toml
[dependencies]
lumen-browser = { bundled = true }
```

They live in their own `browser` namespace and reach what a browser offers a
page outside its own document, so they do something only in a web build. On
the desktop each one raises `browser::<function> runs only in a browser`.
Navigation is not here; [pages](../guides/pages.md) and links own it. A
function that answers later takes a tag and answers as
`on_browser_<function>(tag, value)`, or `on_browser_<function>_error(tag,
reason)`.

| Builtin | Returns | Behaviour |
| --- | --- | --- |
| `browser::open_popup(url: string, name: string, features: string)` | `bool` | Open a popup window under `name`, with `window.open` features such as `"width=500,height=600"`; false when the browser blocked it. |
| `browser::close_popup(name: string)` | `bool` | Close the popup opened under `name`; false when there is none. |
| `browser::post_message(target: string, data: any, origin: string)` | `bool` | Send `data` to `opener`, `parent`, or a popup by name, for a window at `origin` (`"*"` for any); false when there is no such window. |
| `browser::close_window()` | | Close this window. The browser allows it for a window a script opened. |
| `browser::share(data: {string: any}, tag: string)` | | Open the system share sheet for a `title`, `text` and `url`, and answer with `on_browser_share(tag, true)`. |
| `browser::can_share(data: {string: any})` | `bool` | True when the browser can share this `title`, `text` and `url`. |
| `browser::download_text(filename: string, mime: string, text: string)` | | Save text as a file through the browser's download. |
| `browser::guard_unload(on: bool)` | | While on, leaving or reloading the page asks the visitor to confirm. |
| `browser::match_media(query: string)` | `bool` | Whether a media query matches, such as `"(prefers-color-scheme: dark)"`. Changes after this arrive as `on_browser_media_change(query, matches)`. |
| `browser::pick_file(accept: string, tag: string)` | | Ask the visitor for a text file, `accept` as in `<input accept>`, and answer with `on_browser_pick_file(tag, file)`: a map of `name`, `type`, `size` and `text`. A cancelled picker fails. |
| `browser::request_fullscreen(id: string, tag: string)` | | Show the element with this id fullscreen, or the whole page for `""`, and answer with `on_browser_request_fullscreen(tag, true)`. |
| `browser::exit_fullscreen()` | | Leave fullscreen. |
| `browser::is_fullscreen()` | `bool` | True while something is fullscreen. |

| Event | Arguments |
| --- | --- |
| `on_browser_message` | `origin`, `data`, `source`: `opener`, `parent`, a popup's name, or `""` |
| `on_browser_fullscreen_change` | the fullscreen element's id, or `""`, then whether anything is fullscreen |
| `on_browser_media_change` | `query`, `matches` |

A browser opens a popup, a share sheet, a file picker or fullscreen only just
after the visitor clicked or pressed a key, so call these from a click or key
handler. Asked at any other time, `share`, `pick_file` and
`request_fullscreen` fail with that reason, and `open_popup` answers false.

Every message another window posts to this one arrives, whoever sent it, so a
handler checks `origin` before trusting `data`. A message whose data JSON
cannot write is not delivered. An OAuth flow reads:

```rust
fn on_click(id: string) {
    if id == "sign-in" {
        browser::open_popup("https://auth.example.com/authorize?...", "auth", "width=500,height=600");
    }
}

// The provider redirects the popup to a page of this site, whose script calls
// browser::post_message("opener", {"code": code}, "https://app.example.com").
fn on_browser_message(origin: string, data: {string: any}, source: string) {
    if origin == "https://app.example.com" && source == "auth" {
        lumen::signal_set("auth_code", string(data["code"]));
        browser::close_popup("auth");
    }
}
```

## SVG

These functions come from the `lumen-svg` runtime module, declared under
`[dependencies]` in `lumen.toml`:

```toml
[dependencies]
lumen-svg = { bundled = true }
```

The `<svg-view>` element shows an SVG drawing a script sets as markup. Until
it is given one, and always on the desktop, it shows the content the markup
gives it:

```
<svg-view id="chart" text="Loading the chart" />
```

The functions live in their own `svg` namespace and draw only in a web
build; on the desktop each one raises `svg::<function> runs only in a
browser`.

| Builtin | Returns | Behaviour |
| --- | --- | --- |
| `svg::set_markup(id: string, markup: string)` | | Show this SVG document in the `<svg-view>` with the id, in place of what it showed. Raises when the markup is not well-formed SVG. |
| `svg::set_attribute(id: string, selector: string, name: string, value: string)` | `int` | Set an attribute on every element the CSS selector matches in the drawing; how many it matched. |

Markup is parsed as SVG, never as HTML, and cleaned before it reaches the
page: `<script>` and `<foreignObject>` elements, `on...` event attributes, and
any attribute naming a `javascript:` URL are taken out, and `set_attribute`
refuses to set one. A call naming an element that is not in the page yet is
kept and applied when the element arrives, and `set_attribute` then answers
0. The drawing fills the element's box.

## Diagnostics

```rust
lumen::print(args: any)
```

Stringifies its arguments, joins them with a space, and emits the line through
the script command stream, where `lumenc run` prints it prefixed with
`[script]`. candela's own `print` writes to process stdout instead and bypasses
that stream.

## Embedder commands

Two builtins emit a command with no built-in effect under `lumenc run`. They
exist for embedders that read the script command stream directly.

| Builtin | Behaviour |
| --- | --- |
| `lumen::add_clicks(n: int)` | Emit an add-clicks command carrying `n`. |
| `lumen::set_string(key: string, value: string)` | Emit a set-string command carrying `key` and `value`. |

Two more write directly to the element tree by id, without a node handle:

| Builtin | Behaviour |
| --- | --- |
| `lumen::set_text(target_id: string, text: string)` | Replace the text content of the element with that `id`. |
| `lumen::set_src(target_id: string, path: string)` | Swap the asset path of an `<image>` at run time. Paths are app-relative. |

## Native functions from the embedder

An embedder exposes its own functions to the app's script: over the C ABI with
`lumen_app_expose` (see [C ABI](ffi.md)), from Rust with the SDK, or from a Rust
plugin. Call them by namespace:

```rust
fn on_start() {
    let t = native::now_ms();
    print(t as int);
}
```

Functions the C ABI and the SDK expose land in the `native` namespace. A plugin
can choose a name of its own instead, and the script calls it there
(`gpio::level(21)`).

You do not declare them. candela resolves a host call through a
`host "<ns>" { .. }` block, and the host writes one for every namespace it bound
from the signatures it was given. A script that spells the block itself keeps
it: the host leaves a namespace the source already declares alone, so an app
written against an earlier release compiles unchanged.

A function described with parameter and return types is declared with them,
whatever those types are, and the result is typed as declared, so it composes
with operators the way a value of that type does. A call passing the wrong
types or the wrong number of arguments is refused when it runs, naming the
parameter.

A function with an untyped parameter, a variadic argument list, or an optional
trailing argument has no such spelling: it is declared `any name(...)`, takes
any arguments, and returns `any`. Read that result with the `as` downcast,
`v as int`, `v as string` or `v as {string: any}`, the same way a `parse_json`
result is read.

The name is the plugin's to choose, including one candela's own library uses: a
namespaced call takes its type from the block that declares it.

A native function may fail. It raises where it was called, under the kind
`host_fn_error` and naming the function, so a script handles one the way it
handles any other runtime error:

```rust
fn level(pin: int) {
    try {
        return gpio::read(pin);
    } catch "host_fn_error" {
        return -1;
    }
}
```

A plugin can also ship candela source of its own, compiled ahead of the app, to
offer method syntax over its functions. What that looks like is the plugin's
choice; `pin(21).level()` in place of `gpio::level(21)` is the shape to expect.

Two things follow from where the declarations come from. An app calling a
function nothing registered fails the compile, naming it, so `lumenc check` and
`lumenc run` reject a call meant for an embedder they do not carry. And a
`.cdlb` build gets the same synthesized declarations a live compile gets, from
whatever was registered on the host before it compiled. `lumenc build`
declares the functions of every module the app declares under
`[dependencies]`: the ones a module's [web half](web-addons.md) describes, or,
for a module without one, the ones it registers when installed the way a run
installs it. For a function anything else registers, write the `host` block by
hand in a script you will build to an artifact, exactly as you would for an
embedder `lumenc` does not carry.

At the artifact's own load, a declaration with no closure behind it fails the
load and names the function, rather than the call silently doing nothing. That
is what happens when the app was built against a plugin or module that is not
installed where it runs.

Rhai and Lua receive the same functions as plain globals (`now_ms()`), or as a
module or table for a named namespace, because neither needs a declaration to
resolve a call.
