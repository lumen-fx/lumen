"""The process-wide library handle and the helpers every module shares:
raising for a status, the string-out convention, and adopting values Lumen
wrote."""

from __future__ import annotations

import ctypes

from . import _ffi
from .errors import status_to_exception

_LIB: ctypes.CDLL | None = None


def get_library() -> ctypes.CDLL:
    """The loaded ``liblumen``, loaded and version-checked on first use. See
    :func:`lumen._ffi.load_library` for where it is looked for."""

    global _LIB
    if _LIB is None:
        _LIB = _ffi.load_library()
    return _LIB


def last_error(lib: ctypes.CDLL) -> str | None:
    """The message the last failing call recorded, or ``None``."""

    ptr = lib.lumen_last_error()
    return ptr.decode("utf-8", errors="replace") if ptr else None


def check(status: int, op: str) -> None:
    """Raise the :class:`~lumen.errors.LumenError` subclass for a non-OK
    status, with the message the failing call recorded."""

    if status == _ffi.LumenStatus.OK:
        return
    lib = get_library()
    detail = last_error(lib)
    if detail is None:
        canonical = lib.lumen_status_message(status)
        detail = canonical.decode("utf-8", errors="replace") if canonical else "failed"
    raise status_to_exception(status, f"{op}: {detail}")


def read_string(cfunc, op: str, *lead) -> str:
    """Call a ``(..., buf, buf_len, out_len)`` getter twice, sizing then
    filling, and return the text. Raises on any status but OK."""

    out_len = ctypes.c_size_t(0)
    status = cfunc(*lead, None, 0, ctypes.byref(out_len))
    if status == _ffi.LumenStatus.ERR_BUFFER_TOO_SMALL:
        buf = ctypes.create_string_buffer(out_len.value)
        check(cfunc(*lead, buf, out_len.value, ctypes.byref(out_len)), op)
        return buf.value.decode("utf-8", errors="replace")
    check(status, op)
    return ""


def take_value(value: _ffi.LumenValue) -> object:
    """Copy a value Lumen wrote into plain Python, then release Lumen's."""

    try:
        return _ffi.from_lumen_value(value)
    finally:
        get_library().lumen_value_free(ctypes.byref(value))
