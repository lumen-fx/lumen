"""A todo list built from Python: rows are created in the ready hook, a click
marks a row done, and a timer sweeps the done rows away.

Run it with ``lumenc run`` from this directory.
"""

from lumen import App, document, signal, window

IDEAS = ["Buy milk", "Write the docs", "Ship the SDK", "Water the plants"]

app = App()
remaining = signal("remaining", 0)


def add_row(title: str) -> None:
    row = document.create("label", text=title)
    row.classes.add("item")
    row.on("click", lambda ev: ev.target.classes.toggle("done"))
    document.get_by_id("todos").append(row)
    remaining.update(lambda n: n + 1)


def sweep() -> None:
    for row in document.query_all(".item.done"):
        row.remove()
        remaining.update(lambda n: n - 1)


@app.ready
def start():
    for title in IDEAS[:2]:
        add_row(title)

    added = iter(IDEAS[2:] * 100)
    document.get_by_id("add").on("click", lambda ev: add_row(next(added)))

    summary = document.get_by_id("summary")
    remaining.watch(lambda n: summary.set_text(f"{n} to do"))
    window.set_interval(1.0, sweep)


app.run()
