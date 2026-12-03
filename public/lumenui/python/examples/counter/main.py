"""A counter: three buttons change one signal, and a watcher shows it.

Run it with ``lumenc run`` from this directory.
"""

from lumen import App, document, signal

app = App()
count = signal("count", 0)


@app.ready
def start():
    document.get_by_id("increment").on("click", lambda ev: count.update(lambda n: n + 1))
    document.get_by_id("decrement").on("click", lambda ev: count.update(lambda n: n - 1))
    document.get_by_id("reset").on("click", lambda ev: count.set(0))

    label = document.get_by_id("label")
    count.watch(lambda n: label.set_text("1 click" if n == 1 else f"{n} clicks"))


app.run()
