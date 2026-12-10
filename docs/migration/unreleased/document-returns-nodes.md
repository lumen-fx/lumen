# candela's `document::` functions return nodes, and `document_node()`, `get_by_id()`, `query()` and `create()` are removed

This affects candela scripts that look elements up or create them.

`document::root()`, `document::get_by_id(id)`, `document::query(selector)`,
`document::create(tag)`, `document::focused()`, `document::hovered()` and
`document::pointer_lock_element()` return a `Node` (or `Node[]`) instead of an
`int` handle, so the result takes method calls directly. The prelude's free
functions that did the same job are gone; call the `document::` form:

| Before | After |
| --- | --- |
| `document_node()` | `document::root()` |
| `get_by_id("save")` | `document::get_by_id("save")` |
| `query(".row")` | `document::query(".row")` |
| `create("label")` | `document::create("label")` |
| `if document::focused() != 0 { .. }` | `if document::focused().exists() { .. }` |

`lm_append(parent, tag, cls, text)` takes a `Node` parent and returns the new
`Node`.

A lookup that finds nothing returns a node whose `exists()` is `false`. Where
code needs the `int` handle a host function takes, read it as `n.handle`.

```rust
// Before
fn on_ready() {
    document_node().on("command", "on_command");
    let row = create("row");
    row.add_class("item");
    get_by_id("list").append(row);
}

// After
fn on_ready() {
    document::root().on("command", "on_command");
    let row = document::create("row");
    row.add_class("item");
    document::get_by_id("list").append(row);
}
```

The [candela reference](https://docs.lumenfx.dev/reference/scripting-candela/)
lists every node and event method.

Menus and popovers also open through their node:
`document::get_by_id("actions").open_menu()`, and likewise `open_menu_at(x, y)`,
`close_menu()`, `show_popover()`, `hide_popover()` and `toggle_popover()`.
