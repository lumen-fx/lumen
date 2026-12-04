"""The app's document: find elements, and create new ones.

Mirrors the ``document`` namespace a script uses. Lookups read the tree as of
the last finished tick, with the edits queued since replayed over it, and
return ``None`` when nothing matches; a created element exists at once, and
once it is appended it appears in lookups at once and on screen on the next
tick::

    from lumen import document

    todos = document.get_by_id("todos")
    todos.append(document.create("li", text="milk"))
    for done in document.query_all("li.done"):
        done.remove()
"""

from __future__ import annotations

import ctypes

from ._lib import check, get_library
from .dom import Node, _out_node, _read_nodes

__all__ = [
    "get_by_id",
    "query",
    "query_all",
    "create",
    "root",
    "pointer_lock_element",
    "exit_pointer_lock",
]


def get_by_id(id: str) -> Node | None:
    """The element with ``id``, or ``None`` (``getElementById``)."""

    return _out_node(get_library().lumen_get_by_id, "document.get_by_id", id.encode("utf-8"))


def query(selector: str) -> Node | None:
    """The first element matching the CSS ``selector``, or ``None``
    (``querySelector``)."""

    found = query_all(selector)
    return found[0] if found else None


def query_all(selector: str) -> list[Node]:
    """Every element matching the CSS ``selector``, in document order
    (``querySelectorAll``). Raises :class:`~lumen.errors.LumenCssError` for a
    selector that does not parse."""

    lib = get_library()
    return _read_nodes(lib.lumen_query, "document.query_all", selector.encode("utf-8"))


def create(tag: str, *, text: str | None = None) -> Node:
    """A new, detached ``tag`` element (``createElement``), with ``text`` when
    given. Attach it with :meth:`Node.append` or :meth:`Node.insert_before`."""

    out = ctypes.c_uint64(0)
    check(
        get_library().lumen_document_create(tag.encode("utf-8"), ctypes.byref(out)),
        f"document.create({tag!r})",
    )
    node = Node(out.value)
    if text is not None:
        node.set_text(text)
    return node


def root() -> Node | None:
    """The root element, or ``None`` before the app has built its tree."""

    return _out_node(get_library().lumen_document, "document.root")


def pointer_lock_element() -> Node | None:
    """The element holding the pointer lock, or ``None``."""

    handle = get_library().lumen_pointer_lock_element()
    return Node(handle) if handle else None


def exit_pointer_lock() -> None:
    """Release the pointer lock, whoever holds it (``exitPointerLock``)."""

    check(get_library().lumen_exit_pointer_lock(), "document.exit_pointer_lock")
