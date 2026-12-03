"""ctypes bindings for the Lumen C ABI.

Stdlib-only - no ``cffi``, no build step. This module is the thin layer: it
finds ``liblumen``, checks its ABI version, declares every exported
function's ``argtypes``/``restype``, mirrors the C structs byte-for-byte, and
converts between :class:`LumenValue` and plain Python values. The rest of the
package builds on it; import it directly only for a raw C call.

Source of truth for the layout below: ``src/lib.rs`` and the header pair
``include/{lumen.h,lumen_simple.h}``. Read those before changing a
``_fields_`` list - a mismatched struct layout is silent memory corruption,
not a Python exception.
"""

from __future__ import annotations

import ctypes
import ctypes.util
import os
import shutil
import sys
from pathlib import Path

from .errors import LumenAbiVersionError, LumenLibraryNotFoundError

__all__ = [
    "load_library",
    "LumenKind",
    "LumenStatus",
    "LumenValue",
    "LumenValueData",
    "LumenArrayView",
    "LumenMapView",
    "LumenMapEntry",
    "LumenFnRaw",
    "LumenEventFnRaw",
    "LumenWatchFnRaw",
    "LumenVoidFnRaw",
    "LumenCloseFnRaw",
    "LumenNodeList",
    "LumenRect",
    "LumenScroll",
    "LumenKV",
    "LumenKVList",
    "LumenStrList",
    "LumenPointerState",
    "LumenFrameInfo",
    "LumenEvent",
    "to_lumen_value",
    "from_lumen_value",
    "ABI_MAJOR",
    "ABI_MINOR",
    "ABI_PATCH",
]

# ============================================================
# ABI version this SDK was written against.
#
# Mirrors LUMEN_ABI_{MAJOR,MINOR,PATCH} in src/lib.rs. `load_library()`
# compares it with the loaded library's `lumen_abi_version()` before it
# declares anything else: major and minor must match exactly, because a
# minor bump before 1.0 may change signatures.
# ============================================================

ABI_MAJOR = 0
ABI_MINOR = 21
ABI_PATCH = 0


def _packed(major: int, minor: int, patch: int) -> int:
    return (major << 16) | (minor << 8) | patch


EXPECTED_ABI_VERSION = _packed(ABI_MAJOR, ABI_MINOR, ABI_PATCH)


# ============================================================
# LumenKind / LumenStatus - mirror the Rust #[repr(u32)] enums.
# ============================================================


class LumenKind:
    """Discriminant for :class:`LumenValue`. Not a ``ctypes`` type
    itself - ``LumenValue.kind`` is a plain ``c_uint32``; use these as
    the comparison constants."""

    NIL = 0
    BOOL = 1
    INT = 2
    FLOAT = 3
    STRING = 4
    ARRAY = 5
    MAP = 6


class LumenStatus:
    """Numeric ``LumenStatus`` codes. See :mod:`lumen.errors` for the
    exception each one maps to."""

    OK = 0
    ERR_BAD_PATH = 1
    ERR_BAD_ARG = 2
    ERR_RUNTIME = 3
    ERR_INTERNAL = 4
    ERR_PARSE = 5
    ERR_CSS = 6
    ERR_ASSET = 7
    ERR_WINDOW = 8
    ERR_SCRIPT = 9
    ERR_IO = 10
    ERR_INVALID_HANDLE = 11
    ERR_INVALID_VALUE = 12
    ERR_PANIC = 13
    ERR_BUFFER_TOO_SMALL = 14


# ============================================================
# LumenValue tree - must match the #[repr(C)] layout in lib.rs exactly:
#
#   #[repr(u32)] enum LumenKind { Nil=0, Bool, Int, Float, String, Array, Map }
#
#   #[repr(C)] struct LumenArrayView { items: *const LumenValue, len: usize }
#   #[repr(C)] struct LumenMapView   { entries: *const LumenMapEntry, len: usize }
#
#   #[repr(C)] union LumenValueData {
#       boolean: c_int, integer: i64, float_: f64, string: *const c_char,
#       array: LumenArrayView, map: LumenMapView,
#   }
#
#   #[repr(C)] struct LumenValue { kind: LumenKind, as_: LumenValueData }
#   #[repr(C)] struct LumenMapEntry { key: *const c_char, value: LumenValue }
#
# ctypes lays out Structure/Union fields using the platform C ABI rules
# (same as the Rust compiler's repr(C)), so declaring the fields in the
# same order reproduces the same padding automatically - no manual
# alignment arithmetic needed.
# ============================================================


class LumenValue(ctypes.Structure):
    pass


class LumenArrayView(ctypes.Structure):
    _fields_ = [
        ("items", ctypes.POINTER(LumenValue)),
        ("len", ctypes.c_size_t),
    ]


class LumenMapEntry(ctypes.Structure):
    pass


class LumenMapView(ctypes.Structure):
    _fields_ = [
        ("entries", ctypes.POINTER(LumenMapEntry)),
        ("len", ctypes.c_size_t),
    ]


class LumenValueData(ctypes.Union):
    _fields_ = [
        ("boolean", ctypes.c_int),
        ("integer", ctypes.c_int64),
        ("float_", ctypes.c_double),
        ("string", ctypes.c_char_p),
        ("array", LumenArrayView),
        ("map", LumenMapView),
    ]


LumenValue._fields_ = [
    ("kind", ctypes.c_uint32),
    ("as_", LumenValueData),
]

LumenMapEntry._fields_ = [
    ("key", ctypes.c_char_p),
    ("value", LumenValue),
]

# ============================================================
# Dynamic DOM structs (ABI 0.8 read side, 0.11 introspection, 0.12
# inner_markup). Mirror the #[repr(C)] layouts in lib.rs / the generated
# lumen_simple.h. `LumenNode` and `LumenEventToken` are bare uint64
# typedefs (use ctypes.c_uint64 directly); the rest are Structures.
# ============================================================


class LumenNodeList(ctypes.Structure):
    """Owned list of node handles from a query / children call. Free with
    ``lumen_nodelist_free``."""

    _fields_ = [
        ("ptr", ctypes.POINTER(ctypes.c_uint64)),
        ("len", ctypes.c_size_t),
    ]


class LumenRect(ctypes.Structure):
    """Post-layout box (``rect`` / ``content_rect``). Local ``x`` / ``y``
    relative to the parent; ``client_*`` in window coordinates."""

    _fields_ = [
        ("x", ctypes.c_double),
        ("y", ctypes.c_double),
        ("width", ctypes.c_double),
        ("height", ctypes.c_double),
        ("client_x", ctypes.c_double),
        ("client_y", ctypes.c_double),
    ]


class LumenScroll(ctypes.Structure):
    """Scroll offsets + travel limits (``scroll``)."""

    _fields_ = [
        ("x", ctypes.c_double),
        ("y", ctypes.c_double),
        ("max_x", ctypes.c_double),
        ("max_y", ctypes.c_double),
    ]


class LumenKV(ctypes.Structure):
    """One owned ``(key, value)`` pair in a :class:`LumenKVList`."""

    _fields_ = [
        ("key", ctypes.c_char_p),
        ("value", ctypes.c_char_p),
    ]


class LumenKVList(ctypes.Structure):
    """Owned key-value buffer from a string-map introspection read. Free
    with ``lumen_kvlist_free``."""

    _fields_ = [
        ("ptr", ctypes.POINTER(LumenKV)),
        ("len", ctypes.c_size_t),
    ]


class LumenStrList(ctypes.Structure):
    """Owned string buffer from ``classes`` / ``components``. Free with
    ``lumen_strlist_free``."""

    _fields_ = [
        ("ptr", ctypes.POINTER(ctypes.c_char_p)),
        ("len", ctypes.c_size_t),
    ]


class LumenPointerState(ctypes.Structure):
    """Pointer state snapshot (``pointer_state``)."""

    _fields_ = [
        ("x", ctypes.c_double),
        ("y", ctypes.c_double),
        ("inside", ctypes.c_int),
        ("buttons", ctypes.c_uint32),
        ("shift", ctypes.c_int),
        ("ctrl", ctypes.c_int),
        ("alt", ctypes.c_int),
        ("super_", ctypes.c_int),
    ]


class LumenFrameInfo(ctypes.Structure):
    """Per-frame counters (``frame_info``)."""

    _fields_ = [
        ("frame", ctypes.c_uint64),
        ("dt_ms", ctypes.c_double),
        ("dirty_count", ctypes.c_uint64),
    ]


class LumenEvent(ctypes.Structure):
    """Scalar snapshot of a dynamic DOM event (ABI 0.10). String fields
    (type / key / value) are read separately via the current-event
    getters. Field order mirrors ``LumenEvent`` in lumen.h."""

    _fields_ = [
        ("target", ctypes.c_uint64),
        ("current_target", ctypes.c_uint64),
        ("local_x", ctypes.c_double),
        ("local_y", ctypes.c_double),
        ("client_x", ctypes.c_double),
        ("client_y", ctypes.c_double),
        ("delta_x", ctypes.c_double),
        ("delta_y", ctypes.c_double),
        ("button", ctypes.c_int64),
        ("shift", ctypes.c_uint8),
        ("ctrl", ctypes.c_uint8),
        ("alt", ctypes.c_uint8),
        ("super_", ctypes.c_uint8),
        ("pointer_id", ctypes.c_uint64),
        ("pressure", ctypes.c_double),
        ("tangential_pressure", ctypes.c_double),
        ("tilt_x", ctypes.c_double),
        ("tilt_y", ctypes.c_double),
        ("twist", ctypes.c_double),
        ("width", ctypes.c_double),
        ("height", ctypes.c_double),
        ("buttons", ctypes.c_uint32),
        ("pointer_type", ctypes.c_uint8),
        ("is_primary", ctypes.c_uint8),
        ("movement_x", ctypes.c_double),
        ("movement_y", ctypes.c_double),
        ("delta_mode", ctypes.c_uint32),
    ]


# Callback signatures. The package passes one module-level trampoline per
# signature and tells calls apart by `user_data`, which carries a key into the
# package's callback table (see `lumen._callbacks`), so no per-callback ctypes
# object has to outlive its C registration.
#
#   LumenEventFn  void (*)(const LumenEvent* event, void* user_data)
#   LumenFn       void (*)(LumenValue* out, int argc, const LumenValue* argv,
#                          void* user_data)      result through `out`
#   LumenWatchFn  void (*)(const char* name, const LumenValue* value,
#                          void* user_data)
#   LumenReadyFn / LumenTimerFn / LumenFreeFn  void (*)(void* user_data)
#   LumenCloseFn  int (*)(void* user_data)      nonzero allows the close
#
# `LumenFn` writes its result through `out` because ctypes cannot build a
# callback whose restype is a Structure, and `LumenValue` is too large to come
# back in registers anyway.
LumenEventFnRaw = ctypes.CFUNCTYPE(None, ctypes.POINTER(LumenEvent), ctypes.c_void_p)
LumenFnRaw = ctypes.CFUNCTYPE(
    None,
    ctypes.POINTER(LumenValue),
    ctypes.c_int,
    ctypes.POINTER(LumenValue),
    ctypes.c_void_p,
)
LumenWatchFnRaw = ctypes.CFUNCTYPE(
    None, ctypes.c_char_p, ctypes.POINTER(LumenValue), ctypes.c_void_p
)
LumenVoidFnRaw = ctypes.CFUNCTYPE(None, ctypes.c_void_p)
LumenCloseFnRaw = ctypes.CFUNCTYPE(ctypes.c_int, ctypes.c_void_p)


# ============================================================
# Value marshaling: Python <-> LumenValue
# ============================================================


def to_lumen_value(value: object, keepalive: list) -> LumenValue:
    """Convert a plain Python value into an owned :class:`LumenValue`.

    ``keepalive`` must be a list that outlives the returned
    ``LumenValue`` (e.g. the list backing a callback's per-call scratch
    space) - it collects the intermediate ``bytes``/``ctypes`` buffers
    that back any ``STRING``/``ARRAY``/``MAP`` payload so they aren't
    garbage-collected while C still holds the pointer. Scalar payloads
    (nil/bool/int/float) need no such buffer.

    Supported Python types: ``None``, ``bool``, ``int``, ``float``,
    ``str`` (UTF-8 encoded), ``list``/``tuple`` (-> ``LUMEN_ARRAY``,
    recursively), ``dict`` (-> ``LUMEN_MAP``, keys stringified to
    UTF-8, recursively). Anything else raises ``TypeError`` - callers
    should convert first rather than rely on ``str(value)``.
    """

    if value is None:
        data = LumenValueData(integer=0)
        return LumenValue(kind=LumenKind.NIL, as_=data)
    # bool is a subclass of int in Python -- check it first.
    if isinstance(value, bool):
        data = LumenValueData(boolean=1 if value else 0)
        return LumenValue(kind=LumenKind.BOOL, as_=data)
    if isinstance(value, int):
        data = LumenValueData(integer=value)
        return LumenValue(kind=LumenKind.INT, as_=data)
    if isinstance(value, float):
        data = LumenValueData(float_=value)
        return LumenValue(kind=LumenKind.FLOAT, as_=data)
    if isinstance(value, str):
        buf = ctypes.create_string_buffer(value.encode("utf-8"))
        keepalive.append(buf)
        data = LumenValueData(string=ctypes.cast(buf, ctypes.c_char_p))
        return LumenValue(kind=LumenKind.STRING, as_=data)
    if isinstance(value, (list, tuple)):
        items = [to_lumen_value(v, keepalive) for v in value]
        arr = (LumenValue * len(items))(*items)
        keepalive.append(arr)
        view = LumenArrayView(
            items=ctypes.cast(arr, ctypes.POINTER(LumenValue)), len=len(items)
        )
        data = LumenValueData(array=view)
        return LumenValue(kind=LumenKind.ARRAY, as_=data)
    if isinstance(value, dict):
        entries = []
        for k, v in value.items():
            key_buf = ctypes.create_string_buffer(str(k).encode("utf-8"))
            keepalive.append(key_buf)
            entries.append(
                LumenMapEntry(
                    key=ctypes.cast(key_buf, ctypes.c_char_p),
                    value=to_lumen_value(v, keepalive),
                )
            )
        entry_arr = (LumenMapEntry * len(entries))(*entries)
        keepalive.append(entry_arr)
        view = LumenMapView(
            entries=ctypes.cast(entry_arr, ctypes.POINTER(LumenMapEntry)),
            len=len(entries),
        )
        data = LumenValueData(map=view)
        return LumenValue(kind=LumenKind.MAP, as_=data)
    raise TypeError(
        f"cannot convert {type(value).__name__!r} to a LumenValue; "
        "use None/bool/int/float/str/list/dict"
    )


def from_lumen_value(v: LumenValue) -> object:
    """Copy a (possibly borrowed) :class:`LumenValue` into a plain,
    independent Python value.
    Safe to call on a value borrowed for only the duration of one
    call - nothing in the result aliases C memory afterwards.
    """

    kind = v.kind
    if kind == LumenKind.NIL:
        return None
    if kind == LumenKind.BOOL:
        return v.as_.boolean != 0
    if kind == LumenKind.INT:
        return v.as_.integer
    if kind == LumenKind.FLOAT:
        return v.as_.float_
    if kind == LumenKind.STRING:
        p = v.as_.string
        return p.decode("utf-8", errors="replace") if p else ""
    if kind == LumenKind.ARRAY:
        view = v.as_.array
        if not view.items or view.len == 0:
            return []
        return [from_lumen_value(view.items[i]) for i in range(view.len)]
    if kind == LumenKind.MAP:
        view = v.as_.map
        if not view.entries or view.len == 0:
            return {}
        out = {}
        for i in range(view.len):
            entry = view.entries[i]
            key = entry.key.decode("utf-8", errors="replace") if entry.key else ""
            out[key] = from_lumen_value(entry.value)
        return out
    raise ValueError(f"unknown LumenKind discriminant: {kind}")


# ============================================================
# Library loading
# ============================================================

_PLATFORM_LIBNAMES: dict[str, tuple[str, ...]] = {
    "linux": ("liblumen.so",),
    "darwin": ("liblumen.dylib",),
    "win32": ("lumen.dll",),
}


def _libnames_for_platform() -> tuple[str, ...]:
    for prefix, names in _PLATFORM_LIBNAMES.items():
        if sys.platform.startswith(prefix):
            return names
    # Best-effort fallback for platforms we haven't special-cased.
    return ("liblumen.so", "liblumen.dylib", "lumen.dll")


def _checkout_root() -> Path | None:
    """The Lumen checkout this SDK sits in, or ``None`` for an installed copy.

    Marked by a ``Cargo.toml`` with a ``[workspace]`` table beside
    ``include/lumen.h``. Bounded depth, so a stray copy never walks to ``/``.
    """

    here = Path(__file__).resolve()
    for ancestor in list(here.parents)[:8]:
        manifest = ancestor / "Cargo.toml"
        if manifest.is_file() and (ancestor / "include" / "lumen.h").is_file():
            try:
                text = manifest.read_text(encoding="utf-8", errors="ignore")
            except OSError:
                continue
            if "[workspace]" in text:
                return ancestor
    return None


def _candidate_paths() -> list[Path]:
    """The paths to try, in the documented order:

    1. ``$LUMEN_LIB_DIR`` - a directory holding the library. The same
       variable ``lumenc`` reads, and the one ``lumenc run`` sets for a
       Python app.
    2. Beside the executable, when the app was frozen by ``lumenc package``
       (``sys.frozen`` is set).
    3. The build of the checkout this SDK sits in: ``$CARGO_TARGET_DIR`` (or
       the checkout's ``target/``), ``debug`` then ``release``.
    4. An installed toolchain: beside the ``lumenc`` on ``PATH``, then
       ``$LUMEN_PREFIX/bin`` (``~/.lumen/bin`` by default).

    The system loader's own search comes last, in :func:`load_library`.
    """

    names = _libnames_for_platform()
    dirs: list[Path] = []

    env_dir = os.environ.get("LUMEN_LIB_DIR")
    if env_dir:
        dirs.append(Path(env_dir))

    if getattr(sys, "frozen", False):
        dirs.append(Path(sys.executable).resolve().parent)

    root = _checkout_root()
    if root is not None:
        target = Path(os.environ.get("CARGO_TARGET_DIR") or root / "target")
        dirs.extend(target / profile for profile in ("debug", "release"))

    lumenc = shutil.which("lumenc")
    if lumenc:
        dirs.append(Path(lumenc).resolve().parent)
    dirs.append(Path(os.environ.get("LUMEN_PREFIX", Path.home() / ".lumen")) / "bin")

    return [d / name for d in dirs for name in names]


def load_library(path: str | os.PathLike | None = None) -> ctypes.CDLL:
    """Locate and load ``liblumen``, check its ABI version, then declare every
    exported function's prototype.

    Args:
        path: Skip the search and load this exact file.

    Raises:
        LumenLibraryNotFoundError: no candidate existed and the system loader
            found none either.
        LumenAbiVersionError: the library's ``lumen_abi_version()`` has a
            different major or minor version than this SDK.
    """

    lib: ctypes.CDLL | None = None
    tried: list[str] = []

    if path is not None:
        tried.append(str(path))
        lib = ctypes.CDLL(str(path))
    else:
        for candidate in _candidate_paths():
            tried.append(str(candidate))
            if candidate.is_file():
                lib = ctypes.CDLL(str(candidate))
                break
        if lib is None:
            found = ctypes.util.find_library("lumen")
            if found:
                tried.append(found)
                lib = ctypes.CDLL(found)

    if lib is None:
        raise LumenLibraryNotFoundError(
            "could not locate liblumen. Install the Lumen toolchain, or build it "
            "with `cargo build -p lumen` and set LUMEN_LIB_DIR to the directory "
            f"holding it. Tried: {tried}"
        )

    # The version check comes before any other prototype: a library from
    # another ABI may lack a symbol this SDK declares, and the mismatch is
    # the error worth reporting.
    lib.lumen_abi_version.argtypes = []
    lib.lumen_abi_version.restype = ctypes.c_uint32
    version = lib.lumen_abi_version()
    major, minor, patch = version >> 16, (version >> 8) & 0xFF, version & 0xFF
    if (major, minor) != (ABI_MAJOR, ABI_MINOR):
        raise LumenAbiVersionError(
            f"lumen ABI mismatch: this SDK speaks {ABI_MAJOR}.{ABI_MINOR}.{ABI_PATCH} "
            f"but the library at {tried[-1]} reports {major}.{minor}.{patch}. "
            "Install the SDK release that matches the toolchain, or point "
            "LUMEN_LIB_DIR at a library of this version."
        )

    _declare_prototypes(lib)
    return lib


def _declare_prototypes(lib: ctypes.CDLL) -> None:
    """Set ``argtypes``/``restype`` for every ``lumen_*`` export.

    Cross-referenced against ``include/lumen.h`` and ``lumen_simple.h``.
    ``lumen_abi_version`` is declared by :func:`load_library`, before the
    version check.
    """

    c = ctypes
    P = ctypes.POINTER

    lib.lumen_artifact_format.argtypes = []
    lib.lumen_artifact_format.restype = c.c_char_p

    lib.lumen_app_new.argtypes = [c.c_char_p]
    lib.lumen_app_new.restype = c.c_void_p

    lib.lumen_app_new_from_lmna.argtypes = [c.c_char_p, c.c_size_t, c.c_char_p]
    lib.lumen_app_new_from_lmna.restype = c.c_void_p

    # Callback parameters are declared as void*; the call sites pass one of
    # the trampolines above cast to c_void_p, and the key in user_data.
    lib.lumen_app_expose.argtypes = [c.c_void_p, c.c_char_p, c.c_uint32, c.c_void_p, c.c_void_p]
    lib.lumen_app_expose.restype = c.c_uint32
    lib.lumen_app_on_ready.argtypes = [c.c_void_p, c.c_void_p, c.c_void_p]
    lib.lumen_app_on_ready.restype = c.c_uint32
    lib.lumen_app_on_close.argtypes = [c.c_void_p, c.c_void_p, c.c_void_p]
    lib.lumen_app_on_close.restype = c.c_uint32

    lib.lumen_app_run_headless.argtypes = [c.c_void_p, c.c_uint32]
    lib.lumen_app_run_headless.restype = c.c_uint32

    lib.lumen_signal_watch.argtypes = [c.c_char_p, c.c_void_p, c.c_void_p, c.c_void_p]
    lib.lumen_signal_watch.restype = c.c_uint64
    lib.lumen_signal_unwatch.argtypes = [c.c_uint64]
    lib.lumen_signal_unwatch.restype = c.c_uint32

    lib.lumen_window_set_timeout.argtypes = [c.c_double, c.c_void_p, c.c_void_p, c.c_void_p]
    lib.lumen_window_set_timeout.restype = c.c_uint64
    lib.lumen_window_set_interval.argtypes = [c.c_double, c.c_void_p, c.c_void_p, c.c_void_p]
    lib.lumen_window_set_interval.restype = c.c_uint64
    lib.lumen_window_clear_timer.argtypes = [c.c_uint64]
    lib.lumen_window_clear_timer.restype = c.c_uint32

    lib.lumen_app_set_title.argtypes = [c.c_void_p, c.c_char_p]
    lib.lumen_app_set_title.restype = c.c_uint32

    lib.lumen_app_set_size.argtypes = [c.c_void_p, c.c_uint32, c.c_uint32]
    lib.lumen_app_set_size.restype = c.c_uint32

    lib.lumen_app_free.argtypes = [c.c_void_p]
    lib.lumen_app_free.restype = None

    lib.lumen_app_run.argtypes = [c.c_void_p]
    lib.lumen_app_run.restype = c.c_uint32

    lib.lumen_last_error.argtypes = []
    lib.lumen_last_error.restype = c.c_char_p

    lib.lumen_last_error_global.argtypes = []
    lib.lumen_last_error_global.restype = c.c_char_p

    lib.lumen_signal_clear.argtypes = [c.c_char_p]
    lib.lumen_signal_clear.restype = c.c_uint32

    lib.lumen_signal_set_array.argtypes = [c.c_char_p, P(LumenValue)]
    lib.lumen_signal_set_array.restype = c.c_uint32

    lib.lumen_signal_set_str.argtypes = [c.c_char_p, c.c_char_p]
    lib.lumen_signal_set_str.restype = c.c_uint32

    # `buf` is a char* buffer and `out_len` a size_t*;
    # LUMEN_ERR_BUFFER_TOO_SMALL (14) sets *out_len to the required
    # capacity (byte length + 1 for the NUL).
    lib.lumen_signal_get_str.argtypes = [
        c.c_char_p,
        c.c_char_p,
        c.c_size_t,
        P(c.c_size_t),
    ]
    lib.lumen_signal_get_str.restype = c.c_uint32

    lib.lumen_signal_set_int64.argtypes = [c.c_char_p, c.c_int64]
    lib.lumen_signal_set_int64.restype = c.c_uint32

    lib.lumen_signal_get_int64.argtypes = [c.c_char_p, P(c.c_int64)]
    lib.lumen_signal_get_int64.restype = c.c_uint32

    lib.lumen_signal_set_float64.argtypes = [c.c_char_p, c.c_double]
    lib.lumen_signal_set_float64.restype = c.c_uint32

    lib.lumen_signal_get_float64.argtypes = [c.c_char_p, P(c.c_double)]
    lib.lumen_signal_get_float64.restype = c.c_uint32

    # bool is passed as a single byte on the Rust side (`bool` is
    # 1-byte, repr matches C `_Bool`/`bool` from <stdbool.h>).
    lib.lumen_signal_set_bool.argtypes = [c.c_char_p, c.c_bool]
    lib.lumen_signal_set_bool.restype = c.c_uint32

    lib.lumen_signal_get_bool.argtypes = [c.c_char_p, P(c.c_bool)]
    lib.lumen_signal_get_bool.restype = c.c_uint32

    lib.lumen_signal_set_color.argtypes = [c.c_char_p, P(c.c_uint8)]
    lib.lumen_signal_set_color.restype = c.c_uint32

    lib.lumen_signal_get_color.argtypes = [c.c_char_p, P(c.c_uint8)]
    lib.lumen_signal_get_color.restype = c.c_uint32

    lib.lumen_signal_get_array.argtypes = [c.c_char_p, P(LumenValue)]
    lib.lumen_signal_get_array.restype = c.c_uint32

    lib.lumen_status_message.argtypes = [c.c_uint32]
    lib.lumen_status_message.restype = c.c_char_p

    # -- the DOM: `LumenNode` / `LumenEventToken` are uint64 handles --
    Node = c.c_uint64
    PNode = P(c.c_uint64)

    # -- query / traversal --
    lib.lumen_query.argtypes = [c.c_char_p, P(LumenNodeList)]
    lib.lumen_query.restype = c.c_uint32
    lib.lumen_query_len.argtypes = [c.c_char_p, P(c.c_size_t)]
    lib.lumen_query_len.restype = c.c_uint32
    lib.lumen_query_single.argtypes = [c.c_char_p, PNode]
    lib.lumen_query_single.restype = c.c_uint32
    lib.lumen_get_by_id.argtypes = [c.c_char_p, PNode]
    lib.lumen_get_by_id.restype = c.c_uint32
    lib.lumen_document.argtypes = [PNode]
    lib.lumen_document.restype = c.c_uint32
    lib.lumen_node_parent.argtypes = [Node, PNode]
    lib.lumen_node_parent.restype = c.c_uint32
    lib.lumen_node_first_child.argtypes = [Node, PNode]
    lib.lumen_node_first_child.restype = c.c_uint32
    lib.lumen_node_last_child.argtypes = [Node, PNode]
    lib.lumen_node_last_child.restype = c.c_uint32
    lib.lumen_node_next.argtypes = [Node, PNode]
    lib.lumen_node_next.restype = c.c_uint32
    lib.lumen_node_prev.argtypes = [Node, PNode]
    lib.lumen_node_prev.restype = c.c_uint32
    lib.lumen_node_children.argtypes = [Node, P(LumenNodeList)]
    lib.lumen_node_children.restype = c.c_uint32
    lib.lumen_node_closest.argtypes = [Node, c.c_char_p, PNode]
    lib.lumen_node_closest.restype = c.c_uint32
    lib.lumen_node_valid.argtypes = [Node, P(c.c_int)]
    lib.lumen_node_valid.restype = c.c_uint32
    lib.lumen_node_set_pointer_capture.argtypes = [Node, c.c_uint64]
    lib.lumen_node_set_pointer_capture.restype = c.c_uint32
    lib.lumen_node_release_pointer_capture.argtypes = [Node, c.c_uint64]
    lib.lumen_node_release_pointer_capture.restype = c.c_uint32
    lib.lumen_node_has_pointer_capture.argtypes = [Node, c.c_uint64, P(c.c_int)]
    lib.lumen_node_has_pointer_capture.restype = c.c_uint32
    lib.lumen_node_request_pointer_lock.argtypes = [Node]
    lib.lumen_node_request_pointer_lock.restype = c.c_uint32
    lib.lumen_exit_pointer_lock.argtypes = []
    lib.lumen_exit_pointer_lock.restype = c.c_uint32
    lib.lumen_pointer_lock_element.argtypes = []
    lib.lumen_pointer_lock_element.restype = c.c_uint64
    lib.lumen_nodelist_get.argtypes = [LumenNodeList, c.c_size_t, PNode]
    lib.lumen_nodelist_get.restype = c.c_uint32
    lib.lumen_nodelist_free.argtypes = [LumenNodeList]
    lib.lumen_nodelist_free.restype = None

    # -- introspection reads (maps / lists / geometry) --
    lib.lumen_node_rect.argtypes = [Node, P(LumenRect)]
    lib.lumen_node_rect.restype = c.c_uint32
    lib.lumen_node_content_rect.argtypes = [Node, P(LumenRect)]
    lib.lumen_node_content_rect.restype = c.c_uint32
    lib.lumen_node_scroll.argtypes = [Node, P(LumenScroll)]
    lib.lumen_node_scroll.restype = c.c_uint32
    lib.lumen_node_is_visible.argtypes = [Node, P(c.c_int)]
    lib.lumen_node_is_visible.restype = c.c_uint32
    lib.lumen_node_z_index.argtypes = [Node, P(c.c_int)]
    lib.lumen_node_z_index.restype = c.c_uint32
    lib.lumen_node_entity_id.argtypes = [Node, P(c.c_uint32), P(c.c_uint32)]
    lib.lumen_node_entity_id.restype = c.c_uint32
    lib.lumen_node_computed_style.argtypes = [Node, P(LumenKVList)]
    lib.lumen_node_computed_style.restype = c.c_uint32
    lib.lumen_node_attrs.argtypes = [Node, P(LumenKVList)]
    lib.lumen_node_attrs.restype = c.c_uint32
    lib.lumen_node_inline_style.argtypes = [Node, P(LumenKVList)]
    lib.lumen_node_inline_style.restype = c.c_uint32
    lib.lumen_node_component.argtypes = [Node, c.c_char_p, P(LumenKVList)]
    lib.lumen_node_component.restype = c.c_uint32
    lib.lumen_node_classes.argtypes = [Node, P(LumenStrList)]
    lib.lumen_node_classes.restype = c.c_uint32
    lib.lumen_node_components.argtypes = [Node, P(LumenStrList)]
    lib.lumen_node_components.restype = c.c_uint32
    lib.lumen_node_outer_markup.argtypes = [Node, P(c.c_char_p)]
    lib.lumen_node_outer_markup.restype = c.c_uint32
    lib.lumen_node_inner_markup.argtypes = [Node, P(c.c_char_p)]
    lib.lumen_node_inner_markup.restype = c.c_uint32
    lib.lumen_dump_tree.argtypes = [P(c.c_char_p)]
    lib.lumen_dump_tree.restype = c.c_uint32
    lib.lumen_pointer_state.argtypes = [P(LumenPointerState)]
    lib.lumen_pointer_state.restype = c.c_uint32
    lib.lumen_frame_info.argtypes = [P(LumenFrameInfo)]
    lib.lumen_frame_info.restype = c.c_uint32
    lib.lumen_signals_all.argtypes = [P(LumenKVList)]
    lib.lumen_signals_all.restype = c.c_uint32

    # -- window (ABI 0.16): `LumenWindow` is a uint64 handle, 0 = current --
    Window = c.c_uint64
    lib.lumen_window_set_title.argtypes = [Window, c.c_char_p]
    lib.lumen_window_set_title.restype = c.c_uint32
    lib.lumen_window_title.argtypes = [Window, c.c_char_p, c.c_size_t, P(c.c_size_t)]
    lib.lumen_window_title.restype = c.c_uint32
    lib.lumen_window_set_size.argtypes = [Window, c.c_float, c.c_float]
    lib.lumen_window_set_size.restype = c.c_uint32
    lib.lumen_window_size.argtypes = [Window, P(c.c_float), P(c.c_float)]
    lib.lumen_window_size.restype = c.c_uint32
    lib.lumen_window_dpr.argtypes = [Window, P(c.c_float)]
    lib.lumen_window_dpr.restype = c.c_uint32
    lib.lumen_window_close.argtypes = [Window]
    lib.lumen_window_close.restype = c.c_uint32
    lib.lumen_app_quit.argtypes = []
    lib.lumen_app_quit.restype = c.c_uint32
    lib.lumen_window_set_href.argtypes = [c.c_char_p]
    lib.lumen_window_set_href.restype = c.c_uint32
    lib.lumen_window_reload.argtypes = []
    lib.lumen_window_reload.restype = c.c_uint32
    lib.lumen_window_location_path.argtypes = [c.c_char_p, c.c_size_t, P(c.c_size_t)]
    lib.lumen_window_location_path.restype = c.c_uint32
    lib.lumen_history_back.argtypes = []
    lib.lumen_history_back.restype = c.c_uint32
    lib.lumen_history_forward.argtypes = []
    lib.lumen_history_forward.restype = c.c_uint32
    lib.lumen_history_go.argtypes = [c.c_int]
    lib.lumen_history_go.restype = c.c_uint32

    # -- releasers for owned introspection buffers --
    lib.lumen_kvlist_free.argtypes = [LumenKVList]
    lib.lumen_kvlist_free.restype = None
    lib.lumen_strlist_free.argtypes = [LumenStrList]
    lib.lumen_strlist_free.restype = None
    lib.lumen_string_free.argtypes = [c.c_char_p]
    lib.lumen_string_free.restype = None

    # -- writes (queue on the external DOM bus) --
    lib.lumen_node_set_attr.argtypes = [Node, c.c_char_p, c.c_char_p]
    lib.lumen_node_set_attr.restype = c.c_uint32
    lib.lumen_node_remove_attr.argtypes = [Node, c.c_char_p]
    lib.lumen_node_remove_attr.restype = c.c_uint32
    lib.lumen_node_set_text.argtypes = [Node, c.c_char_p]
    lib.lumen_node_set_text.restype = c.c_uint32
    lib.lumen_node_set_inner_markup.argtypes = [Node, c.c_char_p]
    lib.lumen_node_set_inner_markup.restype = c.c_uint32
    lib.lumen_node_class_add.argtypes = [Node, c.c_char_p]
    lib.lumen_node_class_add.restype = c.c_uint32
    lib.lumen_node_class_remove.argtypes = [Node, c.c_char_p]
    lib.lumen_node_class_remove.restype = c.c_uint32
    lib.lumen_node_class_toggle.argtypes = [Node, c.c_char_p]
    lib.lumen_node_class_toggle.restype = c.c_uint32
    lib.lumen_node_set_style.argtypes = [Node, c.c_char_p, c.c_char_p]
    lib.lumen_node_set_style.restype = c.c_uint32
    lib.lumen_node_remove_style.argtypes = [Node, c.c_char_p]
    lib.lumen_node_remove_style.restype = c.c_uint32

    # -- structure --
    lib.lumen_document_create.argtypes = [c.c_char_p, PNode]
    lib.lumen_document_create.restype = c.c_uint32
    lib.lumen_node_clone.argtypes = [Node, PNode]
    lib.lumen_node_clone.restype = c.c_uint32
    lib.lumen_node_append.argtypes = [Node, Node]
    lib.lumen_node_append.restype = c.c_uint32
    lib.lumen_node_insert_before.argtypes = [Node, Node, Node]
    lib.lumen_node_insert_before.restype = c.c_uint32
    lib.lumen_node_set_parent.argtypes = [Node, Node]
    lib.lumen_node_set_parent.restype = c.c_uint32
    lib.lumen_node_replace_with.argtypes = [Node, Node]
    lib.lumen_node_replace_with.restype = c.c_uint32
    lib.lumen_node_remove.argtypes = [Node]
    lib.lumen_node_remove.restype = c.c_uint32

    # -- events --
    lib.lumen_on.argtypes = [Node, c.c_char_p, c.c_int, c.c_void_p, c.c_void_p, c.c_void_p]
    lib.lumen_on.restype = c.c_uint64
    lib.lumen_off.argtypes = [c.c_uint64]
    lib.lumen_off.restype = c.c_uint32
    lib.lumen_event_type.argtypes = [c.c_char_p, c.c_size_t, P(c.c_size_t)]
    lib.lumen_event_type.restype = c.c_uint32
    lib.lumen_event_key.argtypes = [c.c_char_p, c.c_size_t, P(c.c_size_t)]
    lib.lumen_event_key.restype = c.c_uint32
    lib.lumen_event_code.argtypes = [c.c_char_p, c.c_size_t, P(c.c_size_t)]
    lib.lumen_event_code.restype = c.c_uint32
    lib.lumen_event_value.argtypes = [c.c_char_p, c.c_size_t, P(c.c_size_t)]
    lib.lumen_event_value.restype = c.c_uint32
    lib.lumen_event_types.argtypes = [P(LumenStrList)]
    lib.lumen_event_types.restype = c.c_uint32
    lib.lumen_event_data.argtypes = [c.c_char_p, c.c_char_p, c.c_size_t, P(c.c_size_t)]
    lib.lumen_event_data.restype = c.c_uint32
    lib.lumen_event_set_data.argtypes = [c.c_char_p, c.c_char_p]
    lib.lumen_event_set_data.restype = c.c_uint32
    lib.lumen_event_target.argtypes = []
    lib.lumen_event_target.restype = c.c_uint64
    lib.lumen_event_current_target.argtypes = []
    lib.lumen_event_current_target.restype = c.c_uint64
    lib.lumen_event_prevent_default.argtypes = []
    lib.lumen_event_prevent_default.restype = c.c_uint32
    lib.lumen_event_stop_propagation.argtypes = []
    lib.lumen_event_stop_propagation.restype = c.c_uint32
    lib.lumen_event_stop_immediate_propagation.argtypes = []
    lib.lumen_event_stop_immediate_propagation.restype = c.c_uint32
    lib.lumen_event_detail.argtypes = [P(LumenValue)]
    lib.lumen_event_detail.restype = c.c_uint32

    # -- script functions (ABI 0.17) --
    lib.lumen_call.argtypes = [
        c.c_char_p,
        c.c_char_p,
        c.c_uint32,
        P(LumenValue),
        P(LumenValue),
    ]
    lib.lumen_call.restype = c.c_uint32
    lib.lumen_value_free.argtypes = [P(LumenValue)]
    lib.lumen_value_free.restype = None
