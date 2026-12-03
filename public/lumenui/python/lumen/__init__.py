"""Python SDK for the Lumen UI framework, over the ``liblumen`` C ABI with
``ctypes``. Stdlib only; it needs the Lumen toolchain installed (or a built
checkout) for the shared library.

A Python app reads like a page script::

    from lumen import App, document, signal, window

    app = App()                      # the lumen.toml beside this script
    count = signal("count", 0)

    @app.ready
    def start():
        document.get_by_id("bump").on("click", lambda ev: count.update(lambda n: n + 1))
        label = document.query("#label")
        count.watch(lambda n: label.set_text(f"{n} clicks"))

    app.run()

Errors raise :class:`LumenError` subclasses (:mod:`lumen.errors`).
"""

from . import document, dom, errors, history, window
from ._version import __version__
from .api import App, call
from .dom import Event, Listener, Node
from .errors import (
    LumenAbiVersionError,
    LumenAssetError,
    LumenBadArgError,
    LumenBadPathError,
    LumenBufferTooSmallError,
    LumenCssError,
    LumenError,
    LumenInternalError,
    LumenInvalidHandleError,
    LumenInvalidValueError,
    LumenIoError,
    LumenLibraryNotFoundError,
    LumenPanicError,
    LumenParseError,
    LumenRuntimeError,
    LumenScriptError,
    LumenWindowError,
)
from .signals import Color, Signal, Watch, signal
from .window import Timer

__all__ = [
    "App",
    "call",
    "document",
    "window",
    "history",
    "dom",
    "errors",
    "signal",
    "Signal",
    "Watch",
    "Color",
    "Node",
    "Event",
    "Listener",
    "Timer",
    "LumenError",
    "LumenBadPathError",
    "LumenBadArgError",
    "LumenRuntimeError",
    "LumenInternalError",
    "LumenParseError",
    "LumenCssError",
    "LumenAssetError",
    "LumenWindowError",
    "LumenScriptError",
    "LumenIoError",
    "LumenInvalidHandleError",
    "LumenInvalidValueError",
    "LumenPanicError",
    "LumenBufferTooSmallError",
    "LumenLibraryNotFoundError",
    "LumenAbiVersionError",
    "__version__",
]
