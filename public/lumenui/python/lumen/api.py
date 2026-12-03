"""The app: :class:`App`, and :func:`call` for the app's script functions.

``App()`` finds the app's ``lumen.toml`` from the script being run, binds the
hooks registered on it, and :meth:`App.run` runs it::

    from lumen import App, document

    app = App()

    @app.ready
    def start():
        document.get_by_id("title").set_text("Hello")

    app.run()

Every callback (ready hooks, listeners, watchers, timers, exposed functions)
runs on the app's tick thread, which is not the thread that called
:meth:`App.run`. ctypes takes the GIL for each call. A slow callback stalls
the app, rendering and input included, until it returns, so hand long work to
a thread of your own. An exception a callback raises is printed and does not
reach the app.
"""

from __future__ import annotations

import ctypes
import inspect
import os
import sys
import threading
from collections.abc import Callable
from pathlib import Path

from . import _callbacks, _ffi
from ._lib import check, get_library, last_error, take_value
from .errors import LumenBadPathError, LumenInvalidHandleError

__all__ = ["App", "call"]


def call(ns: str, name: str, *args: object) -> object:
    """Call the script function ``name`` in namespace ``ns`` and return what
    it returns.

    Reaches every function a module registers (``call("canvas",
    "fill_rect", "art", 0, 0, 10, 10)``), the runtime's own (``ns`` of
    ``""``), and the app's exposed functions (``"native"``). Arguments and
    the result are plain Python values. Raises
    :class:`~lumen.errors.LumenBadArgError` for an unknown function or
    arguments that do not fit, :class:`~lumen.errors.LumenScriptError` when
    the function fails. Callable from any thread once the app runs.
    """

    lib = get_library()
    keepalive: list = []
    argv = (_ffi.LumenValue * max(len(args), 1))(
        *[_ffi.to_lumen_value(a, keepalive) for a in args]
    )
    out = _ffi.LumenValue()
    status = lib.lumen_call(
        ns.encode("utf-8"),
        name.encode("utf-8"),
        len(args),
        ctypes.cast(argv, ctypes.POINTER(_ffi.LumenValue)),
        ctypes.byref(out),
    )
    check(status, f"call({ns!r}, {name!r})")
    return take_value(out)


def _app_dir() -> Path:
    """The directory of the nearest ``lumen.toml`` at or above the program:
    the running script's directory, the executable's for an app frozen by
    ``lumenc package``, the working directory when there is no script."""

    main = sys.modules.get("__main__")
    if getattr(sys, "frozen", False):
        start = Path(sys.executable).resolve().parent
    elif main is not None and getattr(main, "__file__", None):
        start = Path(main.__file__).resolve().parent
    else:
        start = Path.cwd()
    for directory in (start, *start.parents):
        if (directory / "lumen.toml").is_file():
            return directory
    raise LumenBadPathError(
        f"no lumen.toml in {start} or any directory above it; an app keeps its "
        "lumen.toml beside the script that runs it"
    )


def _arity(func: Callable[..., object]) -> int:
    """How many positional parameters ``func`` takes; 0 when it takes
    ``*args`` or cannot be inspected."""

    try:
        params = inspect.signature(func).parameters.values()
    except (TypeError, ValueError):
        return 0
    count = 0
    for p in params:
        if p.kind == p.VAR_POSITIONAL:
            return 0
        if p.kind in (p.POSITIONAL_ONLY, p.POSITIONAL_OR_KEYWORD):
            count += 1
    return count


class App:
    """One Lumen app: the directory holding the ``lumen.toml`` found from the
    running script, and the hooks registered on it.

    Register hooks, then :meth:`run`, which blocks until the app ends and
    consumes the app; an ``App`` runs once.
    """

    def __init__(self) -> None:
        self._lib = get_library()
        self.directory = _app_dir()
        ptr = self._lib.lumen_app_new(os.fspath(self.directory).encode("utf-8"))
        if not ptr:
            raise LumenBadPathError(
                f"App(): {last_error(self._lib) or 'cannot load the app'} ({self.directory})"
            )
        self._ptr: int | None = ptr
        # Keys of the callbacks tied to this app; released when the run ends.
        self._keys: list[int] = []

    def __repr__(self) -> str:
        return f"App({str(self.directory)!r})"

    def _live(self) -> int:
        if self._ptr is None:
            raise LumenInvalidHandleError("this App has already run; an App runs once")
        return self._ptr

    # -- hooks --------------------------------------------------------

    def ready(self, fn: Callable[[], object]) -> Callable[[], object]:
        """Decorator: call ``fn()`` once, on the first tick the tree can be
        queried and before any input is handled. Where an app binds its
        listeners and fills its first lists. Several run in order."""

        key = self._hold(fn)
        check(self._lib.lumen_app_on_ready(self._live(), _READY_TRAMPOLINE, key), "app.ready")
        return fn

    def on_close(self, fn: Callable[[], object]) -> Callable[[], object]:
        """Decorator: call ``fn()`` when the window is asked to close (its
        close button, :func:`lumen.window.close`, :meth:`quit`, SIGINT /
        SIGTERM), before anything is torn down. Return ``False`` to keep the
        window open; any other result lets it close. A second registration
        replaces the first."""

        key = self._hold(fn)
        check(self._lib.lumen_app_on_close(self._live(), _CLOSE_TRAMPOLINE, key), "app.on_close")
        return fn

    def expose(self, name: str):
        """Decorator: make ``fn`` callable from the app's scripts as
        ``name``. A candela script declares ``host "native" { any
        name(...); }`` and calls ``native::name(...)``.

        The arity is the function's number of positional parameters.
        Arguments arrive as plain Python values (``None``, ``bool``,
        ``int``, ``float``, ``str``); the result may also be a ``list`` or
        ``dict``. An exception is printed and the script receives null."""

        def decorator(fn: Callable[..., object]) -> Callable[..., object]:
            key = self._hold(_Exposed(fn))
            check(
                self._lib.lumen_app_expose(
                    self._live(), name.encode("utf-8"), _arity(fn), _EXPOSE_TRAMPOLINE, key
                ),
                f"app.expose({name!r})",
            )
            return fn

        return decorator

    def _hold(self, entry: object) -> int:
        key = _callbacks.hold(entry)
        self._keys.append(key)
        return key

    # -- running ------------------------------------------------------

    def run(self) -> None:
        """Open the window and run until it closes. Started by ``lumenc run
        --headless``, it renders offscreen with the options given there
        instead."""

        self._consume(lambda ptr: self._lib.lumen_app_run(ptr), "app.run")

    def run_headless(self, ticks: int) -> None:
        """Run ``ticks`` ticks with no window and nothing rendered: ready
        hooks, timers, watchers, scripts and signals all run, and no input
        arrives. The entry point for tests."""

        self._consume(
            lambda ptr: self._lib.lumen_app_run_headless(ptr, int(ticks)), "app.run_headless"
        )

    @staticmethod
    def quit() -> None:
        """Ask the running app to quit. Every window is asked to close, and a
        close hook that keeps one open cancels the quit."""

        check(get_library().lumen_app_quit(), "app.quit")

    def _consume(self, run: Callable[[int], int], op: str) -> None:
        ptr = self._live()
        self._ptr = None
        try:
            check(run(ptr), op)
        finally:
            for key in self._keys:
                _callbacks.drop(key)
            self._keys.clear()

    def __del__(self) -> None:
        ptr, self._ptr = getattr(self, "_ptr", None), None
        if ptr is not None:
            try:
                self._lib.lumen_app_free(ptr)
            except Exception:
                pass
        for key in getattr(self, "_keys", ()):
            _callbacks.drop(key)


class _Exposed:
    """An exposed function and the values backing its last result.

    Lumen reads the result through the ``out`` pointer after the callback
    returns, so the buffers a string, list or dict result points into must
    outlive the call. They are kept here, per calling thread, until that
    thread calls the function again.
    """

    __slots__ = ("fn", "_results")

    def __init__(self, fn: Callable[..., object]) -> None:
        self.fn = fn
        self._results: dict[int, tuple[object, list]] = {}

    def __call__(self, out, argc: int, argv) -> None:
        try:
            args = [_ffi.from_lumen_value(argv[i]) for i in range(argc)]
            result = self.fn(*args)
        except Exception:
            _callbacks.report(f"the exposed function {self.fn!r}")
            result = None
        keepalive: list = []
        try:
            value = _ffi.to_lumen_value(result, keepalive)
        except TypeError:
            _callbacks.report(f"the result of {self.fn!r}")
            value = _ffi.to_lumen_value(None, keepalive)
        self._results[threading.get_ident()] = (value, keepalive)
        out[0] = value


@_ffi.LumenVoidFnRaw
def _on_ready(user_data) -> None:
    fn = _callbacks.lookup(user_data)
    if fn is None:
        return
    try:
        fn()
    except Exception:
        _callbacks.report(f"the ready hook {fn!r}")


@_ffi.LumenCloseFnRaw
def _on_close(user_data) -> int:
    fn = _callbacks.lookup(user_data)
    if fn is None:
        return 1
    try:
        return 0 if fn() is False else 1
    except Exception:
        _callbacks.report(f"the close hook {fn!r}")
        return 1


@_ffi.LumenFnRaw
def _on_call(out, argc, argv, user_data) -> None:
    exposed = _callbacks.lookup(user_data)
    if exposed is not None:
        exposed(out, argc, argv)  # type: ignore[operator]


_READY_TRAMPOLINE = ctypes.cast(_on_ready, ctypes.c_void_p)
_CLOSE_TRAMPOLINE = ctypes.cast(_on_close, ctypes.c_void_p)
_EXPOSE_TRAMPOLINE = ctypes.cast(_on_call, ctypes.c_void_p)
