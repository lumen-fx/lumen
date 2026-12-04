"""The SDK against a running app: each test writes a small app (``lumen.toml``,
markup, a ``main.py``) into a temporary directory and runs it in its own
Python process, the way ``lumenc run`` does, then reads what the script
printed.

These load ``liblumen``: build it with ``cargo build -p lumen`` and point
``LUMEN_LIB_DIR`` at the directory holding it (or run from a checkout whose
build the SDK finds on its own). The click test runs the app headless with
offscreen rendering and clicks through the introspection port, so it needs a
free local port.
"""

from __future__ import annotations

import json
import os
import socket
import subprocess
import sys
import tempfile
import textwrap
import time
import unittest
from pathlib import Path

SDK = Path(__file__).resolve().parents[1]

MARKUP = """\
<root>
  <label id="label" bind-text="label" text="0 clicks" />
  <button id="bump" text="Bump" width="120" height="40" />
  <column id="todos" />
  {script}
</root>
"""


def write_app(
    root: Path, main_py: str, *, toml: str = "[mcp]\nport = 0\n", script: str = ""
) -> Path:
    (root / "src").mkdir(parents=True)
    (root / "lumen.toml").write_text(toml, encoding="utf-8")
    tag = '<script src="main.cdl" />' if script else ""
    (root / "src" / "main.lmn").write_text(MARKUP.format(script=tag), encoding="utf-8")
    if script:
        (root / "src" / "main.cdl").write_text(script, encoding="utf-8")
    (root / "main.py").write_text(textwrap.dedent(main_py), encoding="utf-8")
    return root


def env(**extra: str) -> dict[str, str]:
    out = dict(os.environ)
    out["PYTHONPATH"] = os.pathsep.join(filter(None, [str(SDK), out.get("PYTHONPATH")]))
    out.update(extra)
    return out


def results(stdout: str) -> dict:
    """The JSON object the app printed last on a line starting ``RESULT``."""

    for line in reversed(stdout.splitlines()):
        if line.startswith("RESULT "):
            return json.loads(line[len("RESULT ") :])
    raise AssertionError(f"the app printed no RESULT line:\n{stdout}")


class PageScriptTests(unittest.TestCase):
    def run_app(self, main_py: str, **kw: str) -> dict:
        with tempfile.TemporaryDirectory() as tmp:
            app = write_app(Path(tmp), main_py, **kw)
            proc = subprocess.run(
                [sys.executable, "main.py"],
                cwd=app,
                env=env(),
                capture_output=True,
                text=True,
                timeout=300,
            )
        self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr)
        self.assertNotIn("lumen: exception", proc.stderr, proc.stderr)
        return results(proc.stdout)

    def test_ready_builds_the_tree_and_the_timers_read_it_back(self) -> None:
        out = self.run_app(
            """
            import json
            from lumen import App, document, window, signal
            from lumen.errors import LumenError

            app = App()
            seen = {"ticks": 0}

            @app.ready
            def start():
                todos = document.get_by_id("todos")
                seen["root_found"] = document.root() is not None
                for title in ["milk", "eggs"]:
                    li = document.create("label", text=title)
                    li.classes.add("item")
                    li.attrs["data-title"] = title
                    li.style["color"] = "red"
                    todos.append(li)
                seen["missing"] = document.get_by_id("nope")
                every = window.set_interval(0.0, lambda: tick(every))
                window.set_timeout(0.05, check)

            def tick(every):
                seen["ticks"] += 1
                if seen["ticks"] == 3:
                    every.clear()

            def check():
                rows = document.query_all("label.item")
                todos = document.get_by_id("todos")
                seen["rows"] = [n.text for n in rows]
                seen["scoped"] = [n.text for n in todos.query_all(".item")]
                seen["classes"] = sorted(rows[0].classes)
                seen["attr"] = rows[0].attrs["data-title"]
                seen["style"] = rows[0].style["color"]
                seen["parent_is_todos"] = rows[0].parent == todos
                seen["children"] = len(todos.children)
                first, last = todos.first_child, todos.last_child
                seen["order"] = [first.text, last.text]
                seen["siblings"] = [
                    first.next == last,
                    last.prev == first,
                    last.next is None,
                    first.prev is None,
                ]
                seen["contains"] = [todos.contains(first), first.contains(todos)]
                seen["z_index"] = first.z_index
                seen["has_classes"] = "LumenClasses" in first.components
                seen["absent_component"] = todos.component("TextContent")
                try:
                    first.component("NoSuchComponent")
                    seen["unknown_raises"] = False
                except LumenError:
                    seen["unknown_raises"] = True
                print("RESULT", json.dumps(seen), flush=True)
                App.quit()

            app.run_headless(5000)
            """
        )
        self.assertTrue(out["root_found"])
        self.assertIsNone(out["missing"])
        self.assertEqual(out["rows"], ["milk", "eggs"])
        self.assertEqual(out["scoped"], ["milk", "eggs"])
        self.assertEqual(out["classes"], ["item"])
        self.assertEqual(out["attr"], "milk")
        self.assertEqual(out["style"], "red")
        self.assertTrue(out["parent_is_todos"])
        self.assertEqual(out["children"], 2)
        self.assertEqual(out["order"], ["milk", "eggs"])
        self.assertEqual(out["siblings"], [True, True, True, True])
        self.assertEqual(out["contains"], [True, False])
        self.assertEqual(out["z_index"], 0)
        self.assertTrue(out["has_classes"])
        self.assertEqual(out["absent_component"], {})
        self.assertTrue(out["unknown_raises"])
        self.assertEqual(out["ticks"], 3, "the interval cleared itself")

    def test_signals_round_trip_and_watch(self) -> None:
        out = self.run_app(
            """
            import json
            from lumen import App, Color, signal, window

            app = App()
            count = signal("count", 0)
            ratio = signal("ratio", 0.5)
            on = signal("on", False)
            name = signal("name", "a")
            tint = signal("tint", Color(1, 2, 3))
            rows = signal("rows", [{"title": "milk", "n": 1}])
            seen = {"watched": []}

            @app.ready
            def start():
                seen["before"] = count.get()
                count.set(count.get() + 1)
                count.update(lambda n: n + 1)
                seen["after"] = count.get()
                watch = count.watch(lambda n: seen["watched"].append(n))
                seen["values"] = [ratio.get(), on.get(), name.get(), list(tint.get()), rows.get()]
                window.set_timeout(0.02, lambda: count.set(10))
                window.set_timeout(0.08, lambda: finish(watch))

            def finish(watch):
                watch.unwatch()
                count.set(11)
                window.set_timeout(0.05, done)

            def done():
                print("RESULT", json.dumps(seen), flush=True)
                App.quit()

            app.run_headless(5000)
            """
        )
        self.assertEqual(out["before"], 0)
        self.assertEqual(out["after"], 2)
        self.assertEqual(
            out["values"], [0.5, False, "a", [1, 2, 3, 255], [{"title": "milk", "n": "1"}]]
        )
        self.assertEqual(out["watched"], [2, 10], "no delivery after unwatch")

    def test_exposed_functions_return_strings_lists_and_maps(self) -> None:
        # Lumen reads an exposed function's result after the function has
        # returned, so the buffers behind a str / list / dict result have to
        # outlive the call (#664). A script call and many `call()`s both read
        # every result back intact.
        script = """\
import "lumen.cdl";

host "native" {
    fn greeting(...) -> any;
}

fn on_start() {
    signal<string>("from_script").set(native::greeting("script") as string);
}

fn main() {}
"""
        out = self.run_app(
            """
            import json
            from lumen import App, call, signal, window

            app = App()
            seen = {}

            @app.expose("greeting")
            def greeting(who):
                return "hello " + who

            @app.expose("table")
            def table(n):
                items = [str(i) * 8 for i in range(n)]
                return {"name": "x" * n, "items": items, "nested": [{"k": n}]}

            @app.ready
            def start():
                window.set_timeout(0.02, check)

            def check():
                seen["from_script"] = signal("from_script", str).get()
                seen["tables"] = [call("native", "table", n) for n in range(1, 40)]
                seen["greeting"] = call("native", "greeting", "python")
                print("RESULT", json.dumps(seen), flush=True)
                App.quit()

            app.run_headless(5000)
            """,
            script=script,
        )
        self.assertEqual(out["from_script"], "hello script")
        self.assertEqual(out["greeting"], "hello python")
        for n, t in enumerate(out["tables"], start=1):
            self.assertEqual(t["name"], "x" * n)
            self.assertEqual(t["items"], [str(i) * 8 for i in range(n)])
            self.assertEqual(t["nested"], [{"k": n}])

    def test_errors_raise(self) -> None:
        out = self.run_app(
            """
            import json
            import lumen
            from lumen import App, document, signal

            app = App()
            seen = {}

            @app.ready
            def start():
                try:
                    document.query_all("[[[")
                except lumen.LumenCssError:
                    seen["css"] = True
                try:
                    signal("never_written", int).get()
                except lumen.LumenBadArgError:
                    seen["unset"] = True
                try:
                    lumen.call("native", "no_such_function")
                except lumen.LumenBadArgError:
                    seen["call"] = True
                print("RESULT", json.dumps(seen), flush=True)
                App.quit()

            app.run_headless(100)
            try:
                app.run_headless(1)
            except lumen.LumenInvalidHandleError:
                print("RESULT", json.dumps({**seen, "reran": True}), flush=True)
            """
        )
        self.assertEqual(out, {"css": True, "unset": True, "call": True, "reran": True})


def free_port() -> int:
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


class ClickTests(unittest.TestCase):
    """A real click: the app runs headless with offscreen rendering, as under
    ``lumenc run --headless``, and the test clicks the button through the
    introspection port's ``lumen.simulate``."""

    def test_a_listener_bound_in_ready_hears_a_click(self) -> None:
        port = free_port()
        main_py = """
            import json
            from lumen import App, document, signal, window

            app = App()
            clicks = signal("clicks", 0)

            @app.ready
            def start():
                bump = document.get_by_id("bump")

                def on_click(ev):
                    clicks.update(lambda n: n + 1)
                    listener.off()
                    print("RESULT", json.dumps({
                        "same": ev.target == bump,
                        "type": ev.type,
                        "count": clicks.get(),
                    }), flush=True)
                    window.set_timeout(0.05, after)

                def after():
                    # The event outlives its handler as a record, but no
                    # longer acts on the event.
                    try:
                        kept["ev"].prevent_default()
                    except Exception as e:
                        print("STALE", type(e).__name__, flush=True)
                    App.quit()

                kept = {}
                listener = bump.on("click", lambda ev: (kept.setdefault("ev", ev), on_click(ev)))
                rect = lambda: print("RECT", json.dumps(list(bump.rect)), flush=True)
                window.set_timeout(0.2, rect)

            app.run()
            """
        toml = f'[mcp]\nport = {port}\nsimulate = true\n\n[render]\nbackend = "cpu"\n'
        with tempfile.TemporaryDirectory() as tmp:
            app = write_app(Path(tmp), main_py, toml=toml)
            proc = subprocess.Popen(
                [sys.executable, "main.py"],
                cwd=app,
                env=env(LUMEN_HEADLESS="1"),
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
            )
            try:
                lines: list[str] = []
                assert proc.stdout is not None
                rect = None
                for line in proc.stdout:
                    lines.append(line)
                    if line.startswith("RECT "):
                        rect = json.loads(line[len("RECT ") :])
                        break
                self.assertIsNotNone(rect, "".join(lines))
                assert rect is not None
                self.click(port, rect[4] + rect[2] / 2, rect[5] + rect[3] / 2)
                rest, err = proc.communicate(timeout=120)
            finally:
                if proc.poll() is None:
                    proc.kill()
                    proc.wait()
        stdout = "".join(lines) + rest
        self.assertEqual(proc.returncode, 0, stdout + err)
        self.assertNotIn("lumen: exception", err, err)
        self.assertEqual(results(stdout), {"same": True, "type": "click", "count": 1})
        self.assertIn("STALE LumenError", stdout)

    def click(self, port: int, x: float, y: float) -> None:
        deadline = time.monotonic() + 30
        while True:
            try:
                conn = socket.create_connection(("127.0.0.1", port), timeout=30)
                break
            except OSError:
                if time.monotonic() > deadline:
                    raise
                time.sleep(0.1)
        with conn:
            request = {
                "jsonrpc": "2.0",
                "id": 1,
                "method": "lumen.simulate",
                "params": {"kind": "click", "x": x, "y": y},
            }
            conn.sendall((json.dumps(request) + "\n").encode())
            reply = json.loads(conn.makefile().readline())
        self.assertIn("result", reply, reply)


if __name__ == "__main__":
    unittest.main()
