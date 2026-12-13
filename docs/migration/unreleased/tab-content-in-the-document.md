# A tab's content is in the document from the start

Every element of every `<tab>` is in the document as soon as the app starts,
the way a browser has it. `get_by_id`, `query` and `children` find an element
inside a tab nobody has opened yet, from `on_ready` on, and a node a script
appends there stays there until the tab shows. Before, a tab's content was
created the first time the tab showed, so those lookups came back empty.

This affects you if a script relied on that: code that waited for a tab to
show before looking up its content still works, and can now run earlier.
Code that counted on an unopened tab's content being absent (a query that
expected no matches inside hidden tabs, a `<for>` inside a tab whose rows
were only created on first show) now sees that content.

A hidden tab's content is styled and laid out the first time the tab shows,
as before. Until then it has no layout box, so a geometry read such as
a node's `rect()` returns an empty map for it, as for a node created this tick.

Rust code that named `PendingTabBody` or `mount_shown_tabs` reads the
`DeferredContent` marker on the tab instead; `release_shown_tabs` removes it.
