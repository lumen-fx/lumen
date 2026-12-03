# The Python and C++ SDKs are page scripts, and the C ABI is 0.21

The Python and C++ SDKs share one shape: an app finds its `lumen.toml`,
binds listeners in a ready hook, reaches elements through `document`, and
reaches signals by name. The old shapes are removed. The C ABI changed under
them, so C programs rebuild against the new `lumen.h` too.

## Python

`lumen.Model` and its fields, `lumen.raw`, `computed`,
`@app.on_click` / `on_double_click` / `on_long_press`, and the
`__lumen_py_on_*` script shims are gone. `App()` takes no directory: it uses
the `lumen.toml` beside the running script. Title and size come from
`lumen.toml`.

```python
# before
class Counter(lumen.Model):
    count: int = 0

app = lumen.App("counter_app", title="Counter")
state = Counter(app)

@app.on_click("bump")
def bump():
    state.count += 1

app.run()
```

```python
# after
from lumen import App, document, signal

app = App()
count = signal("count", 0)

@app.ready
def start():
    document.get_by_id("bump").on("click", lambda ev: count.update(lambda n: n + 1))

app.run()
```

`lumen.dom.spawn` is `document.create`, `dom.query` / `get_by_id` /
`document()` are `document.query_all` / `get_by_id` / `root()`, and node
methods such as `set_attr`, `add_class` and `inline_style` are the `attrs`,
`classes` and `style` properties. Event fields are attributes
(`ev.target`, `ev.value`) instead of methods. A failing call raises a
`LumenError` subclass where it used to return an empty value.
`LUMEN_LIBRARY_PATH` is gone: set `LUMEN_LIB_DIR` to the directory holding
the library.

## C++

`lumen::App app("dir", {...})`, `on_click`, `lumen::Signal<T>`, `lumen::raw`
and `lumen::dom` are gone, and so is the second `lumen.hpp` under
`include/`. Use `lumen::App app;`, `app.ready(...)`,
`lumen::document::get_by_id(...)`, `node.on("click", ...)` (keep the
returned `Listener`, or call `detach()` on it), and
`lumen::signal("count", 0)`. Errors throw `lumen::Error`.

## C ABI

- Removed `lumen_app_on_click`: bind `click` with `lumen_on` in a
  `lumen_app_on_ready` hook.
- Removed `lumen_navigate` (use `lumen_window_set_href`), `lumen_node_spawn`
  (use `lumen_document_create`), and `lumen_signal_array_len` /
  `lumen_signal_array_get_field` (use `lumen_signal_get_array`).
- Renamed `lumen_navigate_back` / `_forward` to `lumen_history_back` /
  `_forward`, `lumen_current_page` to `lumen_window_location_path`, and
  `lumen_document_spawn` to `lumen_document_create`.
- `lumen_on` and `lumen_signal_watch` take a trailing `LumenFreeFn` (pass
  `NULL` for none), and `lumen_signal_watch` returns a token for
  `lumen_signal_unwatch` instead of a status.

```c
lumen_signal_watch("count", on_count, ud);
LumenWatchToken t = lumen_signal_watch("count", on_count, ud, NULL);
```

New: `lumen_app_on_ready`, `lumen_window_set_timeout`,
`lumen_window_set_interval`, `lumen_window_clear_timer`, and
`lumen_signal_get_array`. The string and array getters now read what the app
wrote, not only what the embedder pushed.
