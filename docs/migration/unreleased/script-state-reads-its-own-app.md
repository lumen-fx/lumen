# Node reads and event listeners belong to their app

This affects Rust SDK and C ABI code that runs more than one app in a process,
most often a test binary whose tests each build an app.

A node's text, attributes, style and computed style, the focused and hovered
node, geometry and frame counters, event listeners, `prevent_default`,
pointer capture and the pointer lock used to be shared by every app in the
process. Each app now keeps its own, as it already kept its own element index.
A read or a new listener reaches the app whose tick runs on the calling
thread, so a Rust system that calls `Node::on`, `node.text()` or
`node.style_get` states its app the same way a lookup does:

```rust
// before
fn bind_save(mut clicks: MessageReader<ClickEvent>) {
    if clicks.read().count() > 0 && let Some(save) = dom::get_by_id("save") {
        save.on("click", |_| println!("saved"));
    }
}

// after
fn bind_save(mut clicks: MessageReader<ClickEvent>, dom: Res<AppDom>) {
    let _dom = dom.enter();
    if clicks.read().count() > 0 && let Some(save) = dom::get_by_id("save") {
        save.on("click", |_| println!("saved"));
    }
}
```

A thread that ticks no app reaches the process's only app, so a process with
one app needs no change. With several apps alive, its reads come back empty
and its listeners reach no app, where before they read whichever app had
ticked last and bound into a registry every app dispatched from. One app's
reset no longer drops another app's listeners.
