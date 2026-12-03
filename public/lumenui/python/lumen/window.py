"""The app's window and its timers, as a script's ``window`` namespace has
them.

The window calls apply to the current window: the one whose event is being
handled, else the primary window. Setters ask for a change, which the window
applies after the tick; getters report what the window has. The timers call
back on the app's tick thread::

    from lumen import window

    sweep = window.set_interval(1.0, remove_done_rows)
    window.set_timeout(5.0, lambda: window.set_title("Still here"))
    sweep.clear()
"""

from __future__ import annotations

import ctypes
from collections.abc import Callable

from . import _callbacks, _ffi
from ._lib import check, get_library, read_string

__all__ = [
    "title",
    "set_title",
    "size",
    "set_size",
    "dpr",
    "close",
    "set_href",
    "reload",
    "location_path",
    "set_timeout",
    "set_interval",
    "Timer",
]

#: The current window (``LUMEN_WINDOW_CURRENT``).
_CURRENT = 0


def title() -> str:
    """The title the window has."""

    lib = get_library()
    return read_string(lib.lumen_window_title, "window.title", _CURRENT)


def set_title(title: str) -> None:
    """Ask for a new window title."""

    check(get_library().lumen_window_set_title(_CURRENT, title.encode("utf-8")), "window.set_title")


def size() -> tuple[float, float]:
    """The window's inner size in logical pixels, ``(width, height)``."""

    w, h = ctypes.c_float(0.0), ctypes.c_float(0.0)
    check(
        get_library().lumen_window_size(_CURRENT, ctypes.byref(w), ctypes.byref(h)),
        "window.size",
    )
    return (w.value, h.value)


def set_size(width: float, height: float) -> None:
    """Ask for a new inner size in logical pixels. The window manager may
    adjust it. Raises :class:`~lumen.errors.LumenBadArgError` unless both
    sides are positive."""

    check(
        get_library().lumen_window_set_size(_CURRENT, float(width), float(height)),
        "window.set_size",
    )


def dpr() -> float:
    """The window's device-pixel ratio."""

    out = ctypes.c_float(1.0)
    check(get_library().lumen_window_dpr(_CURRENT, ctypes.byref(out)), "window.dpr")
    return out.value


def close() -> None:
    """Close the window the way its close button does, so a close hook can
    keep it open. Closing the only window ends the app."""

    check(get_library().lumen_window_close(_CURRENT), "window.close")


def set_href(path: str) -> None:
    """Go to the page at ``path`` (``"settings"``, ``"/user/7"``)."""

    check(get_library().lumen_window_set_href(path.encode("utf-8")), "window.set_href")


def reload() -> None:
    """Load the current page again."""

    check(get_library().lumen_window_reload(), "window.reload")


def location_path() -> str:
    """The current page path; empty before the first page mounts."""

    lib = get_library()
    return read_string(lib.lumen_window_location_path, "window.location_path")


class Timer:
    """A pending timeout or interval. :meth:`clear` cancels it; dropping the
    object does not, as on the web."""

    __slots__ = ("_token",)

    def __init__(self, token: int) -> None:
        self._token = int(token)

    def clear(self) -> None:
        """Cancel the timer. Safe after it fired, from its own callback, and
        twice."""

        if self._token:
            check(get_library().lumen_window_clear_timer(self._token), "timer.clear")
            self._token = 0


def set_timeout(seconds: float, callback: Callable[[], object]) -> Timer:
    """Call ``callback()`` once, ``seconds`` from now, on the app's tick
    thread (``setTimeout``). ``0`` runs it on the next tick."""

    return _set(get_library().lumen_window_set_timeout, "window.set_timeout", seconds, callback)


def set_interval(seconds: float, callback: Callable[[], object]) -> Timer:
    """Call ``callback()`` every ``seconds`` on the app's tick thread until
    the timer is cleared (``setInterval``). ``0`` runs it on every tick."""

    return _set(get_library().lumen_window_set_interval, "window.set_interval", seconds, callback)


def _set(cfunc, op: str, seconds: float, callback: Callable[[], object]) -> Timer:
    key = _callbacks.hold(callback)
    token = cfunc(float(seconds), _TIMER_TRAMPOLINE, key, _callbacks.FREE)
    if token == 0:
        check(_ffi.LumenStatus.ERR_BAD_ARG, op)
    return Timer(token)


@_ffi.LumenVoidFnRaw
def _on_timer(user_data) -> None:
    callback = _callbacks.lookup(user_data)
    if callback is None:
        return
    try:
        callback()
    except Exception:
        _callbacks.report(f"the timer {callback!r}")


_TIMER_TRAMPOLINE = ctypes.cast(_on_timer, ctypes.c_void_p)
