"""The parts of the SDK that work without ``liblumen``: colors, node and
handle identity, the arity rule for exposed functions, and the module
surface. Runnable with ``python -m unittest``."""

from __future__ import annotations

import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

import lumen  # noqa: E402
from lumen import _ffi, document, dom, history, window  # noqa: E402
from lumen.api import _arity  # noqa: E402


class ColorTests(unittest.TestCase):
    def test_component_construction(self) -> None:
        c = lumen.Color(255, 128, 0)
        self.assertEqual(tuple(c), (255, 128, 0, 255))
        self.assertEqual((c.r, c.g, c.b, c.a), (255, 128, 0, 255))

    def test_hex_forms(self) -> None:
        self.assertEqual(tuple(lumen.Color.from_hex("#ff8000")), (255, 128, 0, 255))
        self.assertEqual(tuple(lumen.Color.from_hex("ff8000ff")), (255, 128, 0, 255))
        self.assertEqual(tuple(lumen.Color.from_hex("#f808")), (255, 136, 0, 136))
        self.assertEqual(lumen.Color("#ff8000"), lumen.Color(255, 128, 0))

    def test_to_hex_round_trip(self) -> None:
        self.assertEqual(lumen.Color(1, 2, 3, 160).to_hex(), "#010203a0")

    def test_bad_input(self) -> None:
        with self.assertRaises(ValueError):
            lumen.Color.from_hex("#12345")
        with self.assertRaises(ValueError):
            lumen.Color.from_hex("#gggggg")
        with self.assertRaises(TypeError):
            lumen.Color(255)  # type: ignore[call-arg]


class NodeTests(unittest.TestCase):
    def test_identity(self) -> None:
        a, b = dom.Node(7), dom.Node(7)
        self.assertEqual(a, b)
        self.assertEqual(hash(a), hash(b))
        self.assertNotEqual(a, dom.Node(8))
        self.assertEqual(repr(dom.Node(0x10)), "Node(0x10)")

    def test_an_unbound_listener_and_timer_are_inert(self) -> None:
        dom.Listener(0).off()
        window.Timer(0).clear()
        lumen.Watch(0).unwatch()


class SurfaceTests(unittest.TestCase):
    def test_the_page_script_names(self) -> None:
        for name in ("App", "document", "window", "history", "signal", "call"):
            self.assertIn(name, lumen.__all__)
        for name in ("get_by_id", "query", "query_all", "create", "root"):
            self.assertTrue(callable(getattr(document, name)), name)
        for name in ("set_timeout", "set_interval", "set_href", "location_path", "title"):
            self.assertTrue(callable(getattr(window, name)), name)
        for name in ("back", "forward", "go"):
            self.assertTrue(callable(getattr(history, name)), name)

    def test_the_sdk_speaks_abi_0_21(self) -> None:
        self.assertEqual((_ffi.ABI_MAJOR, _ffi.ABI_MINOR), (0, 21))

    def test_exposed_arity_comes_from_the_signature(self) -> None:
        self.assertEqual(_arity(lambda: None), 0)
        self.assertEqual(_arity(lambda a, b: None), 2)
        self.assertEqual(_arity(lambda *a: None), 0)

    def test_signal_needs_a_known_type(self) -> None:
        with self.assertRaises(TypeError):
            lumen.signal("x", object())


if __name__ == "__main__":
    unittest.main()
