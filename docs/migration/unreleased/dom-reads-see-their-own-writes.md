# DOM reads see the writes made before them

A read of the element tree now answers with the writes a handler made earlier
in the same handler, as a browser does. Before this, a read answered from the
tree as it stood when the tick began, so it lagged one tick behind every
write. This holds in every script host, in the Rust SDK and over the C ABI.

```candela
// before: n was one short, the appended row was not counted yet
// after: n counts the appended row
list.append(row);
let n = list.children().len();
```

The same goes for `parent`, sibling and child traversal, `query`,
`get_by_id`, `exists` and `valid`, `text`, `get_attr`, `id`, `classes`,
`has_class`, `style_get`, `attrs`, `inline_style`, `outer_markup` and
`inner_markup`. A node made with `create` answers its reads at once: its tag,
the classes and text set on it, and its place in the tree once appended.

This affects you if your code works around the lag: a count adjusted by one
after an append, a check that reads a value back before writing it again, or a
read moved to a timer or the next frame so it sees a write. Drop the
workaround; the value is now right where it is read.

Values the engine derives from the tree still update on the next frame:
`computed_style`, `matched_rules`, geometry and visibility. So do the
children of a `clone_deep` copy, of `set_inner_markup` and of a component
instance.
