"""Signals: the named, typed values markup binds to.

``signal(name, initial)`` reaches the signal ``name``, the same cell a
script's ``signal<int>("count")`` reaches and ``bind-text="count"`` shows.
``initial`` fixes the type and is written once; pass a type instead
(``signal("query", str)``) to reach a signal without writing it::

    from lumen import signal

    count = signal("count", 0)
    count.set(count.get() + 1)
    count.update(lambda n: n + 1)
    count.watch(lambda n: print("count is", n))

Types: ``int``, ``float``, ``bool``, ``str``, :class:`Color`, and ``list``
for the array signals ``<for>`` renders (a list of ``dict`` rows, each field
written as text). Reads and writes work from any thread, before and during
the run; a read sees the last write, from Python or from the app.
"""

from __future__ import annotations

import ctypes
from collections.abc import Callable
from typing import Generic, TypeVar

from . import _callbacks, _ffi
from ._lib import check, get_library, read_string, take_value

__all__ = ["Signal", "Watch", "Color", "signal"]

T = TypeVar("T")


class Color(tuple):
    """An RGBA color, four ints in ``0..=255``: ``Color(255, 128, 0)``, or
    CSS hex with ``Color("#ff8000")``. A ``tuple`` with named channels
    :attr:`r`, :attr:`g`, :attr:`b`, :attr:`a`."""

    __slots__ = ()

    def __new__(
        cls,
        r: int | str,
        g: int | None = None,
        b: int | None = None,
        a: int = 255,
    ) -> Color:
        if isinstance(r, str):
            if g is not None or b is not None:
                raise TypeError("Color(hex): pass only the hex string, no other channels")
            return cls.from_hex(r)
        if g is None or b is None:
            raise TypeError("Color(r, g, b[, a]): r, g and b are all required")
        return super().__new__(cls, (int(r), int(g), int(b), int(a)))

    @property
    def r(self) -> int:
        return self[0]

    @property
    def g(self) -> int:
        return self[1]

    @property
    def b(self) -> int:
        return self[2]

    @property
    def a(self) -> int:
        return self[3]

    @classmethod
    def from_hex(cls, value: str) -> Color:
        """Parse ``#rgb``, ``#rgba``, ``#rrggbb`` or ``#rrggbbaa`` (the
        ``#`` is optional; short forms expand as in CSS)."""

        s = value.strip().lstrip("#")
        if len(s) in (3, 4):
            s = "".join(ch * 2 for ch in s)
        if len(s) == 6:
            s += "ff"
        if len(s) != 8:
            raise ValueError(f"Color.from_hex: {value!r} is not #rgb / #rgba / #rrggbb / #rrggbbaa")
        try:
            r, g, b, alpha = (int(s[i : i + 2], 16) for i in (0, 2, 4, 6))
        except ValueError:
            raise ValueError(f"Color.from_hex: {value!r} has non-hex digits") from None
        return super().__new__(cls, (r, g, b, alpha))

    def to_hex(self) -> str:
        """``#rrggbbaa``, lower-case."""

        return "#{:02x}{:02x}{:02x}{:02x}".format(*self)

    @classmethod
    def _from_packed(cls, v: int) -> Color:
        return cls((v >> 24) & 0xFF, (v >> 16) & 0xFF, (v >> 8) & 0xFF, v & 0xFF)

    def __repr__(self) -> str:
        return f"Color(r={self[0]}, g={self[1]}, b={self[2]}, a={self[3]})"


_KINDS: dict[object, str] = {
    bool: "bool",
    int: "int",
    float: "float",
    str: "str",
    Color: "color",
    list: "list",
}


def _kind_of(initial: object) -> str:
    """The kind a type, or a value's type, names. ``bool`` before ``int``,
    since ``bool`` is an ``int`` in Python."""

    if isinstance(initial, type):
        kind = _KINDS.get(initial)
    elif isinstance(initial, bool):
        kind = "bool"
    elif isinstance(initial, Color):
        kind = "color"
    elif isinstance(initial, (list, tuple)):
        kind = "list"
    else:
        kind = _KINDS.get(type(initial))
    if kind is None:
        raise TypeError(
            f"signal: {initial!r} is not an int, float, bool, str, Color or list, "
            "nor one of those types"
        )
    return kind


class Watch:
    """A running :meth:`Signal.watch`. :meth:`unwatch` stops it; dropping the
    object does not."""

    __slots__ = ("_token",)

    def __init__(self, token: int) -> None:
        self._token = int(token)

    def unwatch(self) -> None:
        """Stop calling the watcher. Safe from inside it, and twice."""

        if self._token:
            check(get_library().lumen_signal_unwatch(self._token), "watch.unwatch")
            self._token = 0


class Signal(Generic[T]):
    """A handle on one named signal of a fixed type. Get one with
    :func:`signal`."""

    __slots__ = ("name", "_kind")

    def __init__(self, name: str, kind: str) -> None:
        self.name = name
        self._kind = kind

    def __repr__(self) -> str:
        return f"Signal({self.name!r}, {self._kind})"

    def get(self) -> T:
        """The current value. Raises :class:`~lumen.errors.LumenBadArgError`
        when the signal holds no value of this type."""

        lib = get_library()
        name = self.name.encode("utf-8")
        op = f"signal({self.name!r}).get"
        kind = self._kind
        if kind == "int":
            i = ctypes.c_int64(0)
            check(lib.lumen_signal_get_int64(name, ctypes.byref(i)), op)
            return i.value  # type: ignore[return-value]
        if kind == "float":
            f = ctypes.c_double(0.0)
            check(lib.lumen_signal_get_float64(name, ctypes.byref(f)), op)
            return f.value  # type: ignore[return-value]
        if kind == "bool":
            b = ctypes.c_bool(False)
            check(lib.lumen_signal_get_bool(name, ctypes.byref(b)), op)
            return b.value  # type: ignore[return-value]
        if kind == "str":
            return read_string(lib.lumen_signal_get_str, op, name)  # type: ignore[return-value]
        if kind == "color":
            rgba = (ctypes.c_uint8 * 4)()
            check(lib.lumen_signal_get_color(name, rgba), op)
            return Color(*rgba)  # type: ignore[return-value]
        out = _ffi.LumenValue()
        check(lib.lumen_signal_get_array(name, ctypes.byref(out)), op)
        return take_value(out)  # type: ignore[return-value]

    def set(self, value: T) -> None:
        """Write ``value``. Markup bound to the signal shows it on the next
        tick; :meth:`get` reads it back at once."""

        lib = get_library()
        name = self.name.encode("utf-8")
        op = f"signal({self.name!r}).set"
        kind = self._kind
        if kind == "int":
            status = lib.lumen_signal_set_int64(name, int(value))  # type: ignore[call-overload]
        elif kind == "float":
            status = lib.lumen_signal_set_float64(name, float(value))  # type: ignore[arg-type]
        elif kind == "bool":
            status = lib.lumen_signal_set_bool(name, bool(value))
        elif kind == "str":
            status = lib.lumen_signal_set_str(name, str(value).encode("utf-8"))
        elif kind == "color":
            color = value if isinstance(value, Color) else Color(*value)  # type: ignore[misc]
            status = lib.lumen_signal_set_color(name, (ctypes.c_uint8 * 4)(*color))
        else:
            rows = [{str(k): str(v) for k, v in dict(row).items()} for row in value]  # type: ignore[union-attr]
            keepalive: list = []
            array = _ffi.to_lumen_value(rows, keepalive)
            status = lib.lumen_signal_set_array(name, ctypes.byref(array))
        check(status, op)

    def update(self, fn: Callable[[T], T]) -> None:
        """Write ``fn(current)``: ``count.update(lambda n: n + 1)``."""

        self.set(fn(self.get()))

    def watch(self, fn: Callable[[T], object]) -> Watch:
        """Call ``fn(value)`` on the app's tick thread each time the signal's
        value changes, and once with the value it has when the app first
        observes it. Fires only while the app runs."""

        decode = _decoder(self._kind)
        key = _callbacks.hold((fn, decode))
        token = get_library().lumen_signal_watch(
            self.name.encode("utf-8"), _WATCH_TRAMPOLINE, key, _callbacks.FREE
        )
        if token == 0:
            check(_ffi.LumenStatus.ERR_BAD_ARG, f"signal({self.name!r}).watch")
        return Watch(token)


def signal(name: str, initial: object) -> Signal:
    """The signal ``name``, typed by ``initial``. A value is written as the
    signal's starting value; a type (``int``, ``float``, ``bool``, ``str``,
    ``Color``, ``list``) reaches the signal without writing it."""

    kind = _kind_of(initial)
    handle: Signal = Signal(name, kind)
    if not isinstance(initial, type):
        handle.set(initial)
    return handle


def _decoder(kind: str) -> Callable[[object], object]:
    """Turn the value a watch delivers into the signal's own type."""

    if kind == "color":
        return lambda v: Color._from_packed(v) if isinstance(v, int) else v
    if kind == "float":
        return lambda v: float(v) if isinstance(v, (int, float)) and not isinstance(v, bool) else v
    return lambda v: v


@_ffi.LumenWatchFnRaw
def _on_change(_name, value_ptr, user_data) -> None:
    entry = _callbacks.lookup(user_data)
    if entry is None:
        return
    fn, decode = entry  # type: ignore[misc]
    try:
        value = _ffi.from_lumen_value(value_ptr[0]) if value_ptr else None
        fn(decode(value))
    except Exception:
        _callbacks.report(f"the watcher {fn!r}")


_WATCH_TRAMPOLINE = ctypes.cast(_on_change, ctypes.c_void_p)
