# candela's `signal_array(name)` is replaced by `signal<T[]>(name)`

This affects candela scripts that drive a `<for>` list or keep other array
signals.

An array signal is a `Signal` whose type argument is an array. The element type
is what `get` returns and `push` takes, so a read needs no `as` downcast.
`signal_array(name)` and the `ArraySignal` type are gone:

| Before | After |
| --- | --- |
| `signal_array("rows")` holding records | `signal<{string: any}[]>("rows")` |
| `signal_array("tags")` holding strings | `signal<string[]>("tags")` |
| `signal_array("ids")` holding integers | `signal<int[]>("ids")` |
| `signal_array("mixed")` holding items of several types | `signal<any[]>("mixed")` |
| `rows.get(0) as {string: any}` | `rows.get(0)` |
| `rows.all() as any[]` | `rows.all()` |

The methods are unchanged: `set`, `push`, `get`, `all`, `len`, `remove` and
`clear`.

`get` past the end of the array is a runtime error for a typed array, where it
used to return null. Check `len()` first; `signal<any[]>` still reads a missing
item as null.

```rust
// Before
fn on_start() {
    let rows = signal_array("rows");
    rows.push({"id": "a", "title": "First"});
    let title = (rows.get(0) as {string: any})["title"];
}

// After
fn on_start() {
    let rows = signal<{string: any}[]>("rows");
    rows.push({"id": "a", "title": "First"});
    let title = rows.get(0)["title"];
}
```
