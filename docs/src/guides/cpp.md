# C++ apps

Write a Lumen app's logic in C++17. The UI stays in markup and CSS under
`src/`, as in any Lumen app; your program finds elements, listens for events,
and reads and writes signals, the way a page script does in a browser.

The SDK is one header, `<lumen.hpp>`, over the Lumen runtime library, with no
third-party dependencies. It lives in the Lumen repository under
`public/lumenui/cpp`, with a CMake target that adds the headers and links the
library.

## Quickstart

Install the Lumen toolchain (see [Installing Lumen](../getting-started/install.md)),
which carries the runtime library, and CMake 3.20 or later. An app is a
directory that is both a Lumen app and a CMake project:

```
counter/
  CMakeLists.txt
  lumen.toml
  main.cpp
  src/
    main.lmn
```

```cmake
# CMakeLists.txt
cmake_minimum_required(VERSION 3.20)
project(counter LANGUAGES CXX)

add_subdirectory(path/to/lumen/public/lumenui/cpp lumen_cpp)

add_executable(counter main.cpp)
target_link_libraries(counter PRIVATE lumen::cpp)
```

```toml
# lumen.toml
[app]
id = "com.example.counter"

[window]
title = "Counter"
size = [420, 240]
```

```xml
<!-- src/main.lmn -->
<root>
  <column gap="16" padding="32">
    <label id="label" text="0 clicks" />
    <button id="bump" text="+1" />
  </column>
</root>
```

```cpp
// main.cpp
#include <lumen.hpp>

#include <cstdint>
#include <string>

int main() {
    lumen::App app;
    auto count = lumen::signal("count", 0);

    app.ready([count] {
        auto bump = lumen::document::get_by_id("bump").value();
        bump.on("click", [count](lumen::Event&) {
            count.update([](std::int64_t n) { return n + 1; });
        }).detach();

        auto label = lumen::document::get_by_id("label").value();
        count.watch([label](std::int64_t n) {
            label.set_text(std::to_string(n) + " clicks");
        }).detach();
    });

    app.run();
}
```

Build it and run the program:

```sh
lumenc run counter
./counter/build/counter
```

`lumenc run` sees the CMake project, configures and builds it into `build/`
against the runtime library that ships with `lumenc`, and leaves launching
the program to you. Without `lumenc`, configure CMake yourself and name the
directory holding the library:

```sh
cmake -S counter -B counter/build -DLUMEN_LIB_DIR=$HOME/.lumen/bin
cmake --build counter/build
```

`LUMEN_LIB_DIR` is the directory holding `liblumen.so`, `liblumen.dylib`, or
`lumen.dll` with `lumen.lib`. As an environment variable it works the same.
Left unset, the library comes from pkg-config's `lumen`. A program linked
against a library from `LUMEN_LIB_DIR` finds it from the build tree without
further setup.

A program you launch yourself loads a
[compiler plugin](../reference/lumen-toml.md#plugins) from the registry only
from a directory named in `LUMEN_PLUGIN_DIR`, since `lumenc run` builds the
program but does not start it. Set the variable to the directory holding the
plugin's library, declare the plugin with a `path` source, or run the
package `lumenc package` makes, which carries the plugin.

`lumen::App` finds the app by walking up from the executable's directory to
the nearest `lumen.toml`, so a program built into `build/` finds the app
directory above it. `app.ready` runs once, on the first tick the element tree
exists and before any input arrives, which is where you look elements up and
bind listeners. `app.run()` opens the window and blocks until the app ends.
An `App` runs once and cannot be moved.

The SDK carries a counter, a todo list and an exposed-function example in
`public/lumenui/cpp/examples`, each its own CMake project.

## Finding and changing elements

`lumen::document` mirrors the `document` namespace a script uses:

| Call | Returns |
| --- | --- |
| `document::get_by_id(id)` | The element with that `id`, as `std::optional<Node>`. |
| `document::query(selector)` | The first element matching a CSS selector, as `std::optional<Node>`. |
| `document::query_all(selector)` | Every match, in document order, as `std::vector<Node>`. |
| `document::create(tag)` | A new detached element. |
| `document::root()` | The root element; empty before the tree exists. |

A lookup that finds nothing returns an empty `std::optional`; that is not an
error. Each element is a `lumen::Node`, a cheap handle; two for the same
element compare equal.

```cpp
auto todos = lumen::document::get_by_id("todos").value();
auto item = lumen::document::create("label");
item.set_text("Buy milk");
item.classes().add("item");
item.attrs().set("data-id", "t1");
item.style().set("color", "#7aa2f7");
todos.append(item);

for (const lumen::Node& done : lumen::document::query_all(".item.done")) done.remove();
```

What a `Node` offers:

- Content: `text()` and `set_text(text)`.
- Attributes and style: `attrs()` and `style()` with `get` (an
  `std::optional<std::string>`), `set`, `remove` and `list`, plus
  `attrs().contains`; `classes()` with `add`, `remove`, `toggle`, `contains`
  and `list`; `computed_style()` for every property after the cascade.
- Traversal: `parent()`, `first_child()`, `last_child()`, `next()` and
  `prev()` (each an `std::optional<Node>`), `children()`, and `query`,
  `query_all`, `closest` and `contains` scoped to the element.
- Structure: `append(child)`, `insert_before(child, reference)`,
  `replace_with(other)`, `remove()`, `clone()`, `inner_markup()`,
  `outer_markup()`, and `set_inner_markup(text)` in an app run from source.
  Never pass `set_inner_markup` untrusted text: it builds live elements.
- Layout: `rect()` and `content_rect()` (with `x`, `y` relative to the
  parent and `client_x`, `client_y` in window coordinates), `scroll()`,
  `visible()`, `z_index()`.
- Introspection: `components()` names the inspectable components the
  element carries; `component(name)` lists one component's fields, empty
  when the element lacks it. The names are listed in the
  [C ABI reference](../reference/c-abi.md#introspection).
- Pointer: `set_pointer_capture`, `release_pointer_capture`,
  `has_pointer_capture`, `request_pointer_lock`;
  `document::exit_pointer_lock()` and `document::pointer_lock_element()`
  beside them.

Reads see the tree as of the last finished tick. Edits apply on the next
tick, which is also when they show on screen, so an element you create shows
up in `query` on the tick after you append it. Keep the `Node` that `create`
returned if you need it sooner.

## Handling events

`node.on(type, f)` calls `f(lumen::Event&)` for every event of that type that
reaches the element, and returns a `lumen::Listener`:

```cpp
auto listener = todos.on("click", [](lumen::Event& ev) {
    ev.target().classes().toggle("done");
});
```

A `Listener` unbinds when it is destroyed, and `on` is `[[nodiscard]]` so a
discarded one does not unbind by accident. Keep it as long as the handler
should run, call `off()` to unbind early, or call `detach()` to keep the
binding for the rest of the run. `Listener` is move-only.

Events bubble from the element they happened on up through its ancestors, so
a listener on a list hears clicks on its rows, and `ev.target()` names the
row. `on_capture(type, f)` hears the event on its way down instead. The event
names are the DOM's: `click`, `dblclick`, `contextmenu`, `input`, `change`,
`keydown`, the pointer and drag events, and the events a module raises; the
[C ABI reference](../reference/c-abi.md#event-names) lists them all. Bind
`keydown` on `document::root()` to hear keys app-wide.

The `Event` carries what happened: `type()`, `key()`, `code()`, `value()`
(an `input` or `change` event's text), `target()`, `current_target()`,
`local_x()` and `local_y()` (relative to the target), `client_x()` and
`client_y()`, `delta_x()`, `delta_y()` and `delta_mode()` (a wheel),
`movement_x()` and `movement_y()`, `button()`, `buttons()`, `shift()`,
`ctrl()`, `alt()`, `meta()`, and the pointer's `pointer_id()`,
`pointer_type()`, `is_primary()`, `pressure()`, `tangential_pressure()`,
`tilt_x()`, `tilt_y()`, `twist()`, `width()` and `height()`.

Some calls act on the live event, so they work only while the listener runs:
`prevent_default()`, `stop_propagation()`, `stop_immediate_propagation()`,
`detail()` (what a module's event, a `rangechange` or a popover `toggle`
carries, as a `lumen::Value` map), and a drag's `data_types()`,
`data(kind)` and, in a `dragstart` listener, `set_data(kind, value)`. Called
later, they throw `lumen::Error`.

## Signals

A signal is a named value markup binds to: `bind-text="count"` shows the
signal `count`, and a `<for each="$todos">` renders the rows of `todos`.
`lumen::signal` reaches one from C++:

```cpp
auto count = lumen::signal("count", 0);           // writes 0; a signal<std::int64_t>
lumen::signal<std::string> query("query");        // binds without writing

count.set(count.get() + 1);
count.update([](std::int64_t n) { return n + 1; });

lumen::Watch watch = count.watch([](std::int64_t n) { std::printf("count is %lld\n", (long long)n); });
watch.off();
```

`signal(name, initial)` writes the initial value once and takes its type from
it; `signal<T>(name)` binds to a signal the markup or a script owns without
writing it. `T` is `std::int64_t` (an `int` literal gives one), `double`,
`bool`, `std::string`, `lumen::Color` (`Color{255, 128, 0, 255}` or
`Color::from_hex("#ff8000")`), or `lumen::Rows` for the rows a `<for>`
renders: a `std::vector` of `std::map<std::string, std::string>`.

```cpp
auto todos = lumen::signal("todos", lumen::Rows{{{"id", "1"}, {"title", "Buy milk"}}});
todos.update([](lumen::Rows rows) {
    rows.push_back({{"id", "2"}, {"title", "Write docs"}});
    return rows;
});
```

`get()` throws `lumen::Error` when the signal holds no value of type `T`. A
read sees the last write, from C++ or from the app, as of the last finished
tick. `watch(f)` calls `f(T)` once per tick in which the value changed, and
once with the value it has when the watch starts; it fires only while the app
runs. The `Watch` it returns works like a `Listener`: destroying it stops the
watch, `off()` stops it early, and `detach()` keeps it for the rest of the
run.

## Timers, the window and history

`lumen::window` holds the timers and the window calls a script's `window`
namespace has:

```cpp
lumen::Timer sweep = lumen::window::set_interval(1.0, remove_done_rows);
lumen::window::set_timeout(5.0, [] { lumen::window::set_title("Still here"); });
sweep.clear();
```

`set_timeout(seconds, f)` calls `f()` once; `set_interval(seconds, f)` calls
it every `seconds` until cleared; `0` means the next tick, or every tick.
Both return a `lumen::Timer`. Unlike a `Listener`, a `Timer` is a plain
handle: as on the web, dropping it leaves the timer running, and `clear()`
cancels it, safely from the timer's own callback too.

The window calls apply to the window of the event being handled, else the
main window: `title()`, `set_title(text)`, `size()` (a `Size` with `width`
and `height`), `set_size(w, h)`, `dpr()` and `close()`. The setters ask for a
change, which the window takes after the tick; the getters report what the
window has.

Pages move with `window::set_href(path)`, `window::reload()` and
`window::location_path()`, and `lumen::history` has `back()`, `forward()`
and `go(delta)`. See [Pages](pages.md) for how page paths resolve.

`App::quit()` asks the app to quit. `app.on_close(f)` runs `f` when a window
is asked to close, by its close button, `window::close()`, `App::quit()` or
a signal; return `false` to keep it open:

```cpp
app.on_close([] { return !unsaved_changes(); });
```

## Scripts and native functions

An app can carry a script as well, and the two call each other.

`app.expose(name, f)` makes a C++ function callable from the app's scripts.
Each parameter of `f` is a `const lumen::Value&`, and their number is the
arity scripts call it with; `f` returns a `lumen::Value` or nothing. A
candela script calls it in the `native` namespace:

```cpp
app.expose("greet", [](const lumen::Value& name) {
    return lumen::Value::string("Hello, " + name.as_string() + "!");
});
```

```rust
// src/main.cdl
host "native" {
    fn greet(...) -> any;
}

fn on_start() {
    signal<string>("greeting").set(native::greet("Lumen") as string);
}
```

The `host` block declares the function to candela. A script run from source
finds exposed functions without it; one compiled ahead of time needs it.
Arguments arrive as nil, booleans, integers, floats or strings; the result
may also be an array or a map. See [Scripting](scripting.md) for the script
side.

`lumen::Value` holds any value that crosses: build one with `Value::nil()`,
`boolean`, `integer`, `floating`, `string`, `array` or `map`, check it with
`kind()`, and read it with `as_bool()`, `as_int()`, `as_float()`,
`as_string()`, `as_array()` or `as_map()`, which throw `lumen::Error` for a
value of another kind.

`lumen::call(ns, name, {args...})` goes the other way: it calls any script
function by namespace and name and returns a `lumen::Value`. That reaches a
module's functions, the runtime's own (`ns` of `""`), and the exposed ones
(`"native"`):

```cpp
std::int64_t sum = lumen::call("native", "add", {lumen::Value::integer(20), lumen::Value::integer(22)}).as_int();
```

Each first-party module also has a generated header whose functions carry
the module's types and call `lumen::call` for you, named after the module
without its `lumen-` prefix: `<lumen_canvas.hpp>` with `lumen::canvas`,
`<lumen_storage.hpp>` with `lumen::storage`, and likewise
`lumen_dock`, `lumen_commands`, `lumen_surface`, `lumen_animations` and the
rest. A module's functions are there when `lumen.toml` declares the module
under `[dependencies]`.

```cpp
#include <lumen_animations.hpp>
#include <lumen_canvas.hpp>

lumen::canvas::fill_rect("art", 0, 0, 16, 16);

using lumen::Value;
std::int64_t fade = lumen::animations::animate(
    "card",
    Value::array({Value::map({{"opacity", Value::string("0")}}),
                  Value::map({{"opacity", Value::string("1")}})}),
    Value::map({{"duration", Value::floating(300.0)}}));
lumen::animations::pause(fade);
```

## Packaging

```sh
lumenc package counter
```

`lumenc package` configures and builds the CMake project, copies the
executable in, and assembles a folder with the runtime library, the markup,
stylesheets, scripts and assets. If the project builds more than one
executable, give the app its own directory so the right one is packaged. To
package for another platform, set `CMAKE_TOOLCHAIN_FILE` to a toolchain file
for it. See [Packaging](packaging.md#apps-written-against-an-sdk).

## Threading

Every callback (ready hooks, listeners, watchers, timers, exposed functions,
the close hook) runs on the app's tick thread, which is generally not the
thread that called `app.run()`. A slow callback stalls the app, rendering and
input included, until it returns. Hand long work to a thread of your own and
bring the result back by setting a signal or a zero-second timeout; guard any
state a callback shares with your threads.

The SDK's calls work from any thread, before and during the run. Reads see
the last finished tick and writes apply on the next one, whichever thread
makes them.

## Errors

Every failure throws `lumen::Error`, a `std::runtime_error` whose `what()`
names the operation and carries the runtime's message, and whose `kind()`
names the cause: one `Error::Kind` per [status
code](../reference/c-abi.md#status-codes), plus `abi_mismatch`, which
`lumen::App` throws when the loaded library speaks another ABI than the
header. The header and the library must match in major and minor version.
`App` throws `invalid_handle` when it runs a second time.

An exception a callback throws is caught before it reaches the runtime and
printed to stderr; the app keeps running. A close hook that throws lets the
close go ahead.

## Testing

`app.run_headless(ticks)` runs the app for that many ticks with no window and
nothing rendered: ready hooks, timers, watchers, scripts and signals run, and
no input arrives. A test can check what the app builds from a timer and quit:

```cpp
app.ready([] {
    lumen::window::set_timeout(0.05, [] {
        auto rows = lumen::document::query_all("label.item");
        std::printf("%zu rows\n", rows.size());
        lumen::App::quit();
    });
});
app.run_headless(5000);
```

To run the app rendered offscreen, set `LUMEN_HEADLESS=1` on the process,
with `LUMEN_HEADLESS_TICKS`, `LUMEN_HEADLESS_DPR` and `LUMEN_HEADLESS_SIZE`
as needed, and `app.run()` renders with no window:

```sh
LUMEN_HEADLESS=1 LUMEN_HEADLESS_TICKS=30 ./counter/build/counter
```

With `[mcp] simulate = true` in `lumen.toml`, a test can then click and type
through the app's introspection port; [Testing an
app](testing.md#drive-a-running-app) covers the commands. Run under
`LUMEN_HEADLESS`, the examples in `public/lumenui/cpp/examples` check
themselves and exit non-zero on a failure.
