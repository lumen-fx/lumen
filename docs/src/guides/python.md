# Python apps

Write a Lumen app's logic in Python. The UI stays in markup and CSS under
`src/`, as in any Lumen app; a Python script beside them finds elements,
listens for events, and reads and writes signals, the way a page script does
in a browser.

The SDK is the `lumenui` package, imported as `lumen`. It is pure Python over
the Lumen runtime library, with no dependencies of its own, and needs Python
3.10 or later.

## Quickstart

Install the Lumen toolchain (see [Installing Lumen](../getting-started/install.md)),
then the SDK:

```sh
pip install lumenui
```

An app is a directory with `lumen.toml`, the UI under `src/`, and the script
at the top:

```
counter/
  lumen.toml
  main.py
  src/
    main.lmn
    main.css
```

```toml
# lumen.toml
[app]
id = "com.example.counter"

[window]
title = "Counter"
size = [480, 280]
```

```xml
<!-- src/main.lmn -->
<root>
  <column gap="16" padding="32">
    <label id="label" text="0 clicks" />
    <row gap="8">
      <button id="decrement" text="-1" />
      <button id="increment" text="+1" />
      <button id="reset" text="Reset" />
    </row>
  </column>
</root>
```

```python
# main.py
from lumen import App, document, signal

app = App()
count = signal("count", 0)


@app.ready
def start():
    document.get_by_id("increment").on("click", lambda ev: count.update(lambda n: n + 1))
    document.get_by_id("decrement").on("click", lambda ev: count.update(lambda n: n - 1))
    document.get_by_id("reset").on("click", lambda ev: count.set(0))

    label = document.get_by_id("label")
    count.watch(lambda n: label.set_text(f"{n} clicks"))


app.run()
```

Run it:

```sh
lumenc run counter
```

`lumenc run` sees the Python script and starts it with `python3` (`python` on
Windows), pointing the SDK at the runtime library that ships with `lumenc`.
It looks for `main.py`, `app.py`, `__main__.py` or `run.py`, else the one
`.py` file that imports `lumen`. `python3 main.py` from the app directory
works too.

If the app declares a [compiler plugin](../reference/lumen-toml.md#plugins)
from the registry, `lumenc run` resolves it first and tells the script where
it is through `LUMEN_PLUGIN_DIR`. Started as `python3 main.py`, the app finds
no registry plugin and refuses to start; use `lumenc run`, set
`LUMEN_PLUGIN_DIR` yourself, or declare the plugin with a `path` source.

`App()` finds the app by walking up from the running script's directory to
the nearest `lumen.toml`. `@app.ready` runs once, on the first tick the
element tree exists and before any input arrives, which is where you look
elements up and bind listeners. `app.run()` opens the window and blocks until
the app ends. An `App` runs once.

The SDK carries a counter and a todo list in `public/lumenui/python/examples`.

## Finding and changing elements

`lumen.document` mirrors the `document` namespace a script uses:

| Call | Returns |
| --- | --- |
| `document.get_by_id(id)` | The element with that `id`, or `None`. |
| `document.query(selector)` | The first element matching a CSS selector, or `None`. |
| `document.query_all(selector)` | Every match, in document order. |
| `document.create(tag, text=...)` | A new detached element, with `text` when given. |
| `document.root()` | The root element, or `None` before the tree exists. |

Each element is a `Node`. Two `Node`s for the same element compare equal.

```python
from lumen import document

todos = document.get_by_id("todos")
item = document.create("label", text="Buy milk")
item.classes.add("item")
item.attrs["data-id"] = "t1"
item.style["color"] = "#7aa2f7"
todos.append(item)

for done in document.query_all(".item.done"):
    done.remove()
```

What a `Node` offers:

- Content: `text` reads the text, `set_text(text)` replaces it.
- Attributes and style: `attrs` and `style` are mutable mappings (read,
  assign, `del`); `classes` has `add`, `remove`, `toggle` and `in`;
  `computed_style` is every property after the cascade.
- Traversal: `parent`, `children`, `first_child`, `last_child`, `next`,
  `prev`, and `query`, `query_all`, `closest` and `contains` scoped to the
  element.
- Structure: `append(child)`, `insert_before(child, reference)`,
  `replace_with(other)`, `remove()`, `clone()`, `inner_markup`,
  `outer_markup`, and `set_inner_markup(text)` in an app run from source.
  Never pass `set_inner_markup` untrusted text: it builds live elements.
- Layout: `rect` and `content_rect` (with `x`, `y` relative to the parent and
  `client_x`, `client_y` in window coordinates), `scroll`, `visible`,
  `z_index`.
- Introspection: `components` names the inspectable components the element
  carries; `component(name)` returns one component's fields as a dict, empty
  when the element lacks it. The names are listed in the
  [C ABI reference](../reference/c-abi.md#introspection).
- Pointer: `set_pointer_capture`, `release_pointer_capture`,
  `has_pointer_capture`, `request_pointer_lock`; `document.exit_pointer_lock()`
  and `document.pointer_lock_element()` beside them.

Reads see the tree as of the last finished tick. Edits apply on the next
tick, which is also when they show on screen, so an element you create reads
back from `query` on the tick after you append it. Keep the `Node` that
`create` returned if you need it sooner.

## Handling events

`node.on(type, handler)` calls `handler(event)` for every event of that type
that reaches the element, and returns a `Listener` whose `off()` unbinds it:

```python
def toggle(ev):
    ev.target.classes.toggle("done")

listener = document.get_by_id("todos").on("click", toggle)
...
listener.off()
```

Events bubble from the element they happened on up through its ancestors, so
a listener on a list hears clicks on its rows, and `ev.target` names the row.
`capture=True` hears the event on its way down instead. The event names are
the DOM's: `click`, `dblclick`, `contextmenu`, `input`, `change`, `keydown`,
the pointer and drag events, and the events a module raises; the
[C ABI reference](../reference/c-abi.md#event-names) lists them all. Bind
`keydown` on `document.root()` to hear keys app-wide.

The `Event` a handler receives carries copies of what happened: `type`,
`key`, `code`, `value` (an `input` or `change` event's text), `target`,
`current_target`, `position` (relative to the target), `client_position`,
`delta` and `delta_mode` (a wheel), `movement`, `button`, `buttons`,
`modifiers` (`shift`, `ctrl`, `alt`, `super_`), and the pointer's
`pointer_id`, `pointer_type`, `is_primary`, `pressure`,
`tangential_pressure`, `tilt`, `twist` and `contact_size`.

Some parts act on the live event, so they work only while the handler runs:
`prevent_default()`, `stop_propagation()`, `stop_immediate_propagation()`,
`detail` (what a module's event, a `rangechange` or a popover `toggle`
carries), and a drag's `types`, `get_data(kind)` and, in a `dragstart`
handler, `set_data(kind, value)`. Called after the handler returned, they
raise `LumenError`.

## Signals

A signal is a named value markup binds to: `bind-text="count"` shows the
signal `count`, and a `<for each="$todos">` renders the rows of `todos`.
`signal(name, initial)` reaches one from Python:

```python
from lumen import Color, signal

count = signal("count", 0)          # writes 0, and fixes the type to int
query = signal("query", str)        # a type reaches the signal without writing it

count.set(count.get() + 1)
count.update(lambda n: n + 1)

watch = count.watch(lambda n: print("count is", n))
watch.unwatch()
```

The initial value is written once and fixes the signal's type; pass a type
instead to bind to a signal the markup or a script owns. The types are
`int`, `float`, `bool`, `str`, `Color` (`Color(255, 128, 0)` or
`Color("#ff8000")`), and `list` for the rows a `<for>` renders: a list of
`dict`s, each field stored as text.

```python
todos = signal("todos", [{"id": "1", "title": "Buy milk"}])
todos.update(lambda rows: rows + [{"id": "2", "title": "Write docs"}])
```

`get()` raises `LumenBadArgError` when the signal holds no value of its type.
A read sees the last write, from Python or from the app, as of the last
finished tick. `watch(fn)` calls `fn(value)` once per tick in which the value
changed, and once with the value it has when the app first sees it; it fires
only while the app runs. Dropping the `Watch` does not stop it; `unwatch()`
does.

## Timers, the window and history

`lumen.window` holds the timers and the window calls a script's `window`
namespace has:

```python
from lumen import window

sweep = window.set_interval(1.0, remove_done_rows)
window.set_timeout(5.0, lambda: window.set_title("Still here"))
sweep.clear()
```

`set_timeout(seconds, fn)` calls `fn()` once; `set_interval(seconds, fn)`
calls it every `seconds` until cleared; `0` means the next tick, or every
tick. Both return a `Timer`. As on the web, dropping a `Timer` does not
cancel it; `clear()` does, and is safe from the timer's own callback.

The window calls apply to the window of the event being handled, else the
main window: `title()`, `set_title(text)`, `size()`, `set_size(w, h)`,
`dpr()` and `close()`. The setters ask for a change, which the window takes
after the tick; the getters report what the window has.

Pages move with `window.set_href(path)`, `window.reload()` and
`window.location_path()`, and `lumen.history` has `back()`, `forward()` and
`go(delta)`. See [Pages](pages.md) for how page paths resolve.

`App.quit()` asks the app to quit. `@app.on_close` runs when a window is
asked to close, by its close button, `window.close()`, `App.quit()` or a
signal; return `False` to keep it open:

```python
@app.on_close
def confirm():
    return not unsaved_changes()
```

## Scripts and native functions

An app can carry a script as well, and the two call each other.

`@app.expose(name)` makes a Python function callable from the app's
scripts. A candela script calls it in the `native` namespace:

```python
@app.expose("greeting")
def greeting(who):
    return f"hello {who}"
```

```rust
// src/main.cdl
host "native" {
    fn greeting(...) -> any;
}

fn on_start() {
    signal<string>("message").set(native::greeting("script") as string);
}
```

The `host` block declares the function to candela. A script run from source
finds exposed functions without it; one compiled ahead of time needs it. The
function's arity is its number of positional parameters. Arguments arrive as
`None`, `bool`, `int`, `float` or `str`, and the result may also be a `list`
or a `dict`. An exception in the function is printed and the script receives
null. See [Scripting](scripting.md) for the script side.

`lumen.call(ns, name, *args)` goes the other way: it calls any script
function by namespace and name, with plain Python values, and returns the
result. That reaches a module's functions, the runtime's own (`ns` of
`""`), and the exposed ones (`"native"`):

```python
from lumen import call

call("canvas", "fill_rect", "art", 0, 0, 16, 16)
```

Each first-party module also has a generated wrapper whose functions carry the
module's types and call `lumen.call` for you, named after the module without
its `lumen-` prefix (`lumen.canvas`, `lumen.storage`,
`lumen.dock`, `lumen.commands`, `lumen.surface`, `lumen.animations`, ...).
A module's functions are there when `lumen.toml` declares the module under
`[dependencies]`.

```python
import lumen.animations
import lumen.canvas

lumen.canvas.fill_rect("art", 0, 0, 16, 16)

fade = lumen.animations.animate("card", [{"opacity": "0"}, {"opacity": "1"}], {"duration": 300.0})
lumen.animations.pause(fade)
```

## Packaging

```sh
lumenc package counter
```

`lumenc package` freezes the app into one executable with PyInstaller (`pip
install pyinstaller` first) and assembles a folder with the runtime library,
the markup, stylesheets, scripts and assets beside it. A frozen app finds its
`lumen.toml` and the runtime library beside its executable. Packaging
freezes against the interpreter that runs it, so package on the platform you
ship for. See [Packaging](packaging.md#apps-written-against-an-sdk).

## Threading

Every callback (ready hooks, listeners, watchers, timers, exposed functions,
the close hook) runs on the app's tick thread, which is not the thread that
called `app.run()`, and holds the GIL while it runs. A slow callback stalls
the app, rendering and input included, until it returns. Hand long work to a
thread of your own and bring the result back by setting a signal or a
zero-second timeout.

The SDK's calls work from any thread, before and during the run. Reads see
the last finished tick and writes apply on the next one, whichever thread
makes them.

## Errors

A call the runtime refuses raises a subclass of `lumen.LumenError`, itself a
`RuntimeError`, named after what went wrong: `LumenBadArgError`,
`LumenCssError` (a selector that does not parse), `LumenScriptError` (a
script function that failed), `LumenInvalidHandleError` (an `App` that
already ran), and one per status in the
[C ABI reference](../reference/c-abi.md#status-codes). Each carries the
runtime's message and its `status` code.

Two have no runtime status. `LumenLibraryNotFoundError` means the runtime
library was not found; `LumenAbiVersionError` means the library found speaks
another ABI than the SDK. The SDK and the library must match in major and
minor version, so install the `lumenui` release that matches your `lumenc`.

An exception raised inside a callback is printed to stderr and never reaches
the app, which keeps running.

### Where the runtime library comes from

The SDK opens the first runtime library it finds, in this order:

1. The directory in `LUMEN_LIB_DIR`. `lumenc run` sets it.
2. Beside the executable, in an app frozen by `lumenc package`.
3. The build of the Lumen checkout the SDK sits in: `$CARGO_TARGET_DIR` or
   the checkout's `target/`, `debug` then `release`.
4. Beside the `lumenc` on `PATH`, then `$LUMEN_PREFIX/bin` (`~/.lumen/bin`
   by default).
5. The system loader's own search.

To work on the SDK from a checkout, build the library with `cargo build -p
lumen` and install the package in editable mode with `pip install -e
public/lumenui/python`.

## Testing

`app.run_headless(ticks)` runs the app for that many ticks with no window and
nothing rendered: ready hooks, timers, watchers, scripts and signals run, and
no input arrives. It is the entry point for tests that check what the app
builds:

```python
app = App()

@app.ready
def start():
    window.set_timeout(0.05, check)

def check():
    assert [n.text for n in document.query_all("label.item")] == ["milk", "eggs"]
    App.quit()

app.run_headless(5000)
```

To test with input, run the app rendered offscreen: `lumenc run --headless
--ticks 60 .` starts `app.run()` with no window. Started another way, set
`LUMEN_HEADLESS=1` on the process (with `LUMEN_HEADLESS_TICKS`,
`LUMEN_HEADLESS_DPR` and `LUMEN_HEADLESS_SIZE` as needed).
With `[mcp] simulate = true` in `lumen.toml`, a test can then click and type
through the app's introspection port; [Testing an app](testing.md#drive-a-running-app)
covers the commands. The SDK's own tests in
`public/lumenui/python/tests/test_runtime.py` click a button this way.
