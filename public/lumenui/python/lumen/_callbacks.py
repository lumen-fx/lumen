"""The table every Python callback handed to Lumen lives in.

Lumen calls back through one module-level trampoline per C signature and
passes the ``user_data`` it was registered with; here that is a key into this
table, so the trampolines are plain functions that live as long as the module
and no per-callback ctypes object has to outlive its registration. A callback
whose lifetime Lumen decides (a listener, a watch, a timer) is registered with
:data:`FREE` as its release, and Lumen drops the entry once its last call has
returned.
"""

from __future__ import annotations

import ctypes
import itertools
import sys
import threading
import traceback

from . import _ffi

_lock = threading.Lock()
_table: dict[int, object] = {}
_keys = itertools.count(1)


def hold(entry: object) -> int:
    """Keep ``entry`` alive and return its key, the ``user_data`` to register."""

    key = next(_keys)
    with _lock:
        _table[key] = entry
    return key


def drop(key: int) -> None:
    """Forget ``key``. A no-op for one already gone."""

    with _lock:
        _table.pop(key, None)


def lookup(key: int | None) -> object | None:
    """The entry under ``key``, or ``None`` once it was released."""

    if not key:
        return None
    with _lock:
        return _table.get(key)


def report(what: str) -> None:
    """Print the exception being handled. A Python exception must never
    unwind into Lumen's frames, so every trampoline ends here instead."""

    print(f"lumen: exception in {what}:", file=sys.stderr)
    traceback.print_exc()


@_ffi.LumenVoidFnRaw
def _release(user_data: int | None) -> None:
    if user_data:
        drop(user_data)


#: The ``LumenFreeFn`` every releasable registration passes.
FREE = ctypes.cast(_release, ctypes.c_void_p)


def size() -> int:
    """How many callbacks are held, for tests."""

    with _lock:
        return len(_table)
