"""Elements of the running app: :class:`Node`, the :class:`Event` a listener
receives, and the :class:`Listener` that unbinds it.

A node is a handle on one element, the same one a script's ``document``
calls reach. Reads come from the tree as of the last finished tick, with the
edits queued since replayed over it, so a read made after an edit already sees
it; computed style and geometry update on the next tick. Edits queue for the
app to apply on its next tick, which is also when they show on screen. A call the runtime refuses
raises a :class:`~lumen.errors.LumenError` subclass.

Get nodes from :mod:`lumen.document`::

    from lumen import document

    todos = document.get_by_id("todos")
    li = document.create("li", text="milk")
    li.classes.add("item")
    li.on("click", lambda ev: ev.target.classes.toggle("done"))
    todos.append(li)
"""

from __future__ import annotations

import ctypes
from collections.abc import Callable, Iterator, MutableMapping
from typing import NamedTuple

from . import _callbacks, _ffi
from ._lib import check, get_library, read_string, take_value
from .errors import LumenError

__all__ = [
    "Node",
    "Event",
    "Listener",
    "ClassList",
    "Attributes",
    "Style",
    "Rect",
    "Scroll",
    "Modifiers",
    "PointerState",
    "FrameInfo",
    "dump_tree",
    "signals_all",
    "pointer_state",
    "frame_info",
]


class Rect(NamedTuple):
    """A laid-out box. ``x`` / ``y`` are relative to the parent; ``client_x``
    / ``client_y`` are window coordinates."""

    x: float
    y: float
    width: float
    height: float
    client_x: float
    client_y: float


class Scroll(NamedTuple):
    """Scroll offsets and how far they can go."""

    x: float
    y: float
    max_x: float
    max_y: float


class Modifiers(NamedTuple):
    """The modifier keys held when an event fired."""

    shift: bool
    ctrl: bool
    alt: bool
    super: bool


class PointerState(NamedTuple):
    """Where the pointer is and what it holds (:func:`pointer_state`)."""

    x: float
    y: float
    inside: bool
    buttons: int
    shift: bool
    ctrl: bool
    alt: bool
    super: bool


class FrameInfo(NamedTuple):
    """Per-frame counters (:func:`frame_info`)."""

    frame: int
    dt_ms: float
    dirty_count: int


# ---- owned-buffer readers -------------------------------------------


def _read_kvlist(cfunc, op: str, *lead) -> dict[str, str]:
    lib = get_library()
    out = _ffi.LumenKVList()
    check(cfunc(*lead, ctypes.byref(out)), op)
    try:
        return {
            (out.ptr[i].key or b"").decode("utf-8", errors="replace"): (
                out.ptr[i].value or b""
            ).decode("utf-8", errors="replace")
            for i in range(out.len)
        }
    finally:
        lib.lumen_kvlist_free(out)


def _read_strlist(cfunc, op: str, *lead) -> list[str]:
    lib = get_library()
    out = _ffi.LumenStrList()
    check(cfunc(*lead, ctypes.byref(out)), op)
    try:
        return [(out.ptr[i] or b"").decode("utf-8", errors="replace") for i in range(out.len)]
    finally:
        lib.lumen_strlist_free(out)


def _read_nodes(cfunc, op: str, *lead) -> list[Node]:
    lib = get_library()
    out = _ffi.LumenNodeList()
    check(cfunc(*lead, ctypes.byref(out)), op)
    try:
        return [Node(out.ptr[i]) for i in range(out.len)]
    finally:
        lib.lumen_nodelist_free(out)


def _read_owned_string(cfunc, op: str, *lead) -> str:
    lib = get_library()
    out = ctypes.c_char_p()
    check(cfunc(*lead, ctypes.byref(out)), op)
    if not out:
        return ""
    try:
        return (out.value or b"").decode("utf-8", errors="replace")
    finally:
        lib.lumen_string_free(out)


def _out_node(cfunc, op: str, *lead) -> Node | None:
    out = ctypes.c_uint64(0)
    check(cfunc(*lead, ctypes.byref(out)), op)
    return Node(out.value) if out.value else None


def _utf8(text: str) -> bytes:
    return text.encode("utf-8")


# ---- node -------------------------------------------------------------


class Node:
    """One element of the running app. Cheap to copy; two nodes for the same
    element compare equal."""

    __slots__ = ("_h",)

    def __init__(self, handle: int) -> None:
        self._h = int(handle)

    @property
    def handle(self) -> int:
        """The packed handle the C ABI passes around."""

        return self._h

    def __eq__(self, other: object) -> bool:
        return isinstance(other, Node) and other._h == self._h

    def __hash__(self) -> int:
        return hash(self._h)

    def __repr__(self) -> str:
        return f"Node(0x{self._h:x})"

    @property
    def valid(self) -> bool:
        """Whether the element still exists."""

        out = ctypes.c_int(0)
        check(get_library().lumen_node_valid(self._h, ctypes.byref(out)), "node.valid")
        return out.value != 0

    # -- content --

    @property
    def text(self) -> str:
        """The element's text, as of the last finished tick."""

        return self.attrs.get("text", "")

    def set_text(self, text: str) -> Node:
        """Replace the element's text. Returns the node."""

        check(get_library().lumen_node_set_text(self._h, _utf8(text)), "node.set_text")
        return self

    @property
    def attrs(self) -> Attributes:
        """The element's attributes as a mutable mapping:
        ``node.attrs["href"]``, ``node.attrs["href"] = "/next"``,
        ``del node.attrs["disabled"]``."""

        return Attributes(self)

    @property
    def classes(self) -> ClassList:
        """The element's classes: ``add``, ``remove``, ``toggle``, ``in``."""

        return ClassList(self)

    @property
    def style(self) -> Style:
        """The element's inline style as a mutable mapping:
        ``node.style["color"] = "red"``."""

        return Style(self)

    @property
    def computed_style(self) -> dict[str, str]:
        """Every style property after the cascade, as of the last tick."""

        lib = get_library()
        return _read_kvlist(lib.lumen_node_computed_style, "node.computed_style", self._h)

    @property
    def inner_markup(self) -> str:
        """The element's children as markup text."""

        lib = get_library()
        return _read_owned_string(lib.lumen_node_inner_markup, "node.inner_markup", self._h)

    @property
    def outer_markup(self) -> str:
        """The element and its children as markup text."""

        lib = get_library()
        return _read_owned_string(lib.lumen_node_outer_markup, "node.outer_markup", self._h)

    def set_inner_markup(self, markup: str) -> Node:
        """Replace the element's children with the elements ``markup``
        describes. Parses only in an app run from source. Never pass it text
        from an untrusted source: it builds live elements, handlers included.
        Returns the node."""

        check(
            get_library().lumen_node_set_inner_markup(self._h, _utf8(markup)),
            "node.set_inner_markup",
        )
        return self

    # -- tree --

    @property
    def parent(self) -> Node | None:
        """The parent element, or ``None`` for the root."""

        return _out_node(get_library().lumen_node_parent, "node.parent", self._h)

    @property
    def children(self) -> list[Node]:
        """The child elements, in order."""

        return _read_nodes(get_library().lumen_node_children, "node.children", self._h)

    @property
    def first_child(self) -> Node | None:
        """The first child element."""

        return _out_node(get_library().lumen_node_first_child, "node.first_child", self._h)

    @property
    def last_child(self) -> Node | None:
        """The last child element."""

        return _out_node(get_library().lumen_node_last_child, "node.last_child", self._h)

    @property
    def next(self) -> Node | None:
        """The next sibling."""

        return _out_node(get_library().lumen_node_next, "node.next", self._h)

    @property
    def prev(self) -> Node | None:
        """The previous sibling."""

        return _out_node(get_library().lumen_node_prev, "node.prev", self._h)

    def contains(self, other: Node) -> bool:
        """Whether ``other`` is this node or one of its descendants."""

        current: Node | None = other
        while current is not None:
            if current == self:
                return True
            current = current.parent
        return False

    def query(self, selector: str) -> Node | None:
        """The first descendant matching the CSS ``selector``, or ``None``."""

        found = self.query_all(selector)
        return found[0] if found else None

    def query_all(self, selector: str) -> list[Node]:
        """Every descendant matching the CSS ``selector``, in document order."""

        lib = get_library()
        matches = _read_nodes(lib.lumen_query, "node.query_all", _utf8(selector))
        return [n for n in matches if n != self and self.contains(n)]

    def closest(self, selector: str) -> Node | None:
        """This node or its nearest ancestor matching ``selector``."""

        lib = get_library()
        return _out_node(lib.lumen_node_closest, "node.closest", self._h, _utf8(selector))

    def append(self, child: Node) -> Node:
        """Add ``child`` as the last child. Returns this node."""

        check(get_library().lumen_node_append(self._h, child._h), "node.append")
        return self

    def insert_before(self, child: Node, reference: Node | None) -> Node:
        """Add ``child`` before ``reference`` (at the end for ``None``).
        Returns this node."""

        ref = reference._h if reference is not None else 0
        check(get_library().lumen_node_insert_before(self._h, child._h, ref), "node.insert_before")
        return self

    def replace_with(self, other: Node) -> Node:
        """Put ``other`` where this node is and remove this one. Returns
        ``other``."""

        check(get_library().lumen_node_replace_with(self._h, other._h), "node.replace_with")
        return other

    def remove(self) -> None:
        """Remove the element and everything inside it."""

        check(get_library().lumen_node_remove(self._h), "node.remove")

    def clone(self) -> Node:
        """A detached deep copy of this element."""

        out = ctypes.c_uint64(0)
        check(get_library().lumen_node_clone(self._h, ctypes.byref(out)), "node.clone")
        return Node(out.value)

    # -- layout --

    @property
    def rect(self) -> Rect:
        """The laid-out border box."""

        return self._rect(get_library().lumen_node_rect, "node.rect")

    @property
    def content_rect(self) -> Rect:
        """The laid-out content box."""

        return self._rect(get_library().lumen_node_content_rect, "node.content_rect")

    @property
    def scroll(self) -> Scroll:
        """Scroll offsets, for a scroll container."""

        s = _ffi.LumenScroll()
        check(get_library().lumen_node_scroll(self._h, ctypes.byref(s)), "node.scroll")
        return Scroll(s.x, s.y, s.max_x, s.max_y)

    @property
    def visible(self) -> bool:
        """Whether the element is shown."""

        out = ctypes.c_int(0)
        check(get_library().lumen_node_is_visible(self._h, ctypes.byref(out)), "node.visible")
        return out.value != 0

    @property
    def z_index(self) -> int:
        """The resolved stacking order."""

        out = ctypes.c_int(0)
        check(get_library().lumen_node_z_index(self._h, ctypes.byref(out)), "node.z_index")
        return out.value

    # -- introspection --

    @property
    def components(self) -> list[str]:
        """The names of the inspectable components the element carries, such
        as ``LayoutBox`` and ``Visuals``."""

        lib = get_library()
        return _read_strlist(lib.lumen_node_components, "node.components", self._h)

    def component(self, name: str) -> dict[str, str]:
        """The fields of the component ``name``; an empty dict when the
        element does not carry it. A name outside the inspectable set raises
        :class:`LumenError`."""

        lib = get_library()
        return _read_kvlist(lib.lumen_node_component, "node.component", self._h, _utf8(name))

    def _rect(self, cfunc, op: str) -> Rect:
        r = _ffi.LumenRect()
        check(cfunc(self._h, ctypes.byref(r)), op)
        return Rect(r.x, r.y, r.width, r.height, r.client_x, r.client_y)

    # -- events --

    def on(
        self, event_type: str, handler: Callable[[Event], object], *, capture: bool = False
    ) -> Listener:
        """Call ``handler(event)`` for every ``event_type`` event that reaches
        this element: ``"click"``, ``"dblclick"``, ``"contextmenu"``,
        ``"input"``, ``"change"``, ``"keydown"``, ``"toggle"``, the pointer
        and drag events, and a module's own events. ``capture=True`` hears it
        on the way down instead of on the way up. The handler runs on the
        app's tick thread. Returns the :class:`Listener`; the binding stays
        until :meth:`Listener.off`, whether or not the listener is kept."""

        key = _callbacks.hold(handler)
        token = get_library().lumen_on(
            self._h,
            _utf8(event_type),
            1 if capture else 0,
            _EVENT_TRAMPOLINE,
            key,
            _callbacks.FREE,
        )
        if token == 0:
            # The registration failed and Lumen already released the key.
            check(_ffi.LumenStatus.ERR_BAD_ARG, f"node.on({event_type!r})")
        return Listener(token)

    # -- pointer capture and lock --

    def set_pointer_capture(self, pointer_id: int) -> None:
        """Send pointer ``pointer_id``'s events here until its last button
        comes up, wherever it goes (``setPointerCapture``)."""

        check(
            get_library().lumen_node_set_pointer_capture(self._h, pointer_id),
            "node.set_pointer_capture",
        )

    def release_pointer_capture(self, pointer_id: int) -> None:
        """Give pointer ``pointer_id`` back to hit testing
        (``releasePointerCapture``)."""

        check(
            get_library().lumen_node_release_pointer_capture(self._h, pointer_id),
            "node.release_pointer_capture",
        )

    def has_pointer_capture(self, pointer_id: int) -> bool:
        out = ctypes.c_int(0)
        check(
            get_library().lumen_node_has_pointer_capture(self._h, pointer_id, ctypes.byref(out)),
            "node.has_pointer_capture",
        )
        return out.value != 0

    def request_pointer_lock(self) -> None:
        """Ask for the pointer to be locked to this element
        (``requestPointerLock``). Granted only to the focused element during
        or just after a key or button press; a ``pointerlockchange`` or
        ``pointerlockerror`` event answers."""

        check(get_library().lumen_node_request_pointer_lock(self._h), "node.request_pointer_lock")


class Attributes(MutableMapping[str, str]):
    """A node's attributes. Reads come from the last finished tick; writes
    apply on the next."""

    __slots__ = ("_node",)

    def __init__(self, node: Node) -> None:
        self._node = node

    def _all(self) -> dict[str, str]:
        lib = get_library()
        return _read_kvlist(lib.lumen_node_attrs, "node.attrs", self._node.handle)

    def __getitem__(self, name: str) -> str:
        return self._all()[name]

    def __setitem__(self, name: str, value: str) -> None:
        check(
            get_library().lumen_node_set_attr(self._node.handle, _utf8(name), _utf8(str(value))),
            "node.attrs[...] =",
        )

    def __delitem__(self, name: str) -> None:
        check(
            get_library().lumen_node_remove_attr(self._node.handle, _utf8(name)),
            "del node.attrs[...]",
        )

    def __iter__(self) -> Iterator[str]:
        return iter(self._all())

    def __len__(self) -> int:
        return len(self._all())

    def __repr__(self) -> str:
        return f"Attributes({self._all()!r})"


class Style(MutableMapping[str, str]):
    """A node's inline style. Reads come from the last finished tick; writes
    apply on the next."""

    __slots__ = ("_node",)

    def __init__(self, node: Node) -> None:
        self._node = node

    def _all(self) -> dict[str, str]:
        lib = get_library()
        return _read_kvlist(lib.lumen_node_inline_style, "node.style", self._node.handle)

    def __getitem__(self, name: str) -> str:
        return self._all()[name]

    def __setitem__(self, name: str, value: str) -> None:
        check(
            get_library().lumen_node_set_style(self._node.handle, _utf8(name), _utf8(str(value))),
            "node.style[...] =",
        )

    def __delitem__(self, name: str) -> None:
        check(
            get_library().lumen_node_remove_style(self._node.handle, _utf8(name)),
            "del node.style[...]",
        )

    def __iter__(self) -> Iterator[str]:
        return iter(self._all())

    def __len__(self) -> int:
        return len(self._all())

    def __repr__(self) -> str:
        return f"Style({self._all()!r})"


class ClassList:
    """A node's classes (``classList``)."""

    __slots__ = ("_node",)

    def __init__(self, node: Node) -> None:
        self._node = node

    def _all(self) -> list[str]:
        lib = get_library()
        return _read_strlist(lib.lumen_node_classes, "node.classes", self._node.handle)

    def add(self, name: str) -> None:
        check(get_library().lumen_node_class_add(self._node.handle, _utf8(name)), "classes.add")

    def remove(self, name: str) -> None:
        check(
            get_library().lumen_node_class_remove(self._node.handle, _utf8(name)),
            "classes.remove",
        )

    def toggle(self, name: str) -> None:
        check(
            get_library().lumen_node_class_toggle(self._node.handle, _utf8(name)),
            "classes.toggle",
        )

    def __contains__(self, name: object) -> bool:
        return name in self._all()

    def __iter__(self) -> Iterator[str]:
        return iter(self._all())

    def __len__(self) -> int:
        return len(self._all())

    def __repr__(self) -> str:
        return f"ClassList({self._all()!r})"


# ---- events -----------------------------------------------------------


class Listener:
    """A bound event handler. :meth:`off` unbinds it (``removeEventListener``);
    dropping the object does not."""

    __slots__ = ("_token",)

    def __init__(self, token: int) -> None:
        self._token = int(token)

    @property
    def token(self) -> int:
        return self._token

    def off(self) -> None:
        """Unbind the handler. Safe from inside the handler itself, and safe
        to call twice."""

        if self._token:
            check(get_library().lumen_off(self._token), "listener.off")
            self._token = 0


class Event:
    """What a :meth:`Node.on` handler receives. Every field is copied when
    the event is delivered, so the object stays readable after the handler
    returns; the methods that act on the event (:meth:`prevent_default`,
    :meth:`stop_propagation`, the drag data) work only while it runs."""

    def __init__(self, raw: _ffi.LumenEvent) -> None:
        lib = get_library()
        self._live = True
        self.type: str = read_string(lib.lumen_event_type, "event.type")
        self.key: str = read_string(lib.lumen_event_key, "event.key")
        self.code: str = read_string(lib.lumen_event_code, "event.code")
        self.value: str = read_string(lib.lumen_event_value, "event.value")
        self.target = Node(raw.target)
        self.current_target = Node(raw.current_target)
        self.position: tuple[float, float] = (raw.local_x, raw.local_y)
        self.client_position: tuple[float, float] = (raw.client_x, raw.client_y)
        self.delta: tuple[float, float] = (raw.delta_x, raw.delta_y)
        self.delta_mode: int = raw.delta_mode
        self.movement: tuple[float, float] = (raw.movement_x, raw.movement_y)
        self.button: int = raw.button
        self.buttons: int = raw.buttons
        self.modifiers = Modifiers(
            bool(raw.shift), bool(raw.ctrl), bool(raw.alt), bool(raw.super_)
        )
        self.pointer_id: int = raw.pointer_id
        self.pointer_type: str = ("mouse", "pen", "touch")[raw.pointer_type % 3]
        self.is_primary: bool = bool(raw.is_primary)
        self.pressure: float = raw.pressure
        self.tangential_pressure: float = raw.tangential_pressure
        self.tilt: tuple[float, float] = (raw.tilt_x, raw.tilt_y)
        self.twist: float = raw.twist
        self.contact_size: tuple[float, float] = (raw.width, raw.height)

    def __repr__(self) -> str:
        return f"Event({self.type!r}, target={self.target!r})"

    def _require_live(self, what: str) -> None:
        if not self._live:
            raise LumenError(f"event.{what}: the handler for this {self.type} event has returned")

    def prevent_default(self) -> None:
        """Cancel the default action (a link's navigation for ``click``)."""

        self._require_live("prevent_default")
        check(get_library().lumen_event_prevent_default(), "event.prevent_default")

    def stop_propagation(self) -> None:
        """Keep the event from reaching further elements."""

        self._require_live("stop_propagation")
        check(get_library().lumen_event_stop_propagation(), "event.stop_propagation")

    def stop_immediate_propagation(self) -> None:
        """Keep the event from reaching any further handler, here or above."""

        self._require_live("stop_immediate_propagation")
        check(
            get_library().lumen_event_stop_immediate_propagation(),
            "event.stop_immediate_propagation",
        )

    @property
    def detail(self) -> dict:
        """What a module's own event carries, or a ``rangechange``'s
        ``first`` / ``last``. Empty for the other built-in events."""

        self._require_live("detail")
        out = _ffi.LumenValue()
        check(get_library().lumen_event_detail(ctypes.byref(out)), "event.detail")
        detail = take_value(out)
        return detail if isinstance(detail, dict) else {}

    @property
    def types(self) -> list[str]:
        """The MIME kinds a drag event carries; empty for other events."""

        self._require_live("types")
        lib = get_library()
        return _read_strlist(lib.lumen_event_types, "event.types")

    def get_data(self, kind: str) -> str:
        """What a drag event carries under the MIME kind ``kind``, or ``""``."""

        self._require_live("get_data")
        lib = get_library()
        return read_string(lib.lumen_event_data, "event.get_data", _utf8(kind))

    def set_data(self, kind: str, value: str) -> None:
        """In a ``dragstart`` handler, put ``value`` in the drag under the
        MIME kind ``kind``. Raises in any other handler."""

        self._require_live("set_data")
        check(get_library().lumen_event_set_data(_utf8(kind), _utf8(value)), "event.set_data")


@_ffi.LumenEventFnRaw
def _on_event(event_ptr, user_data) -> None:
    handler = _callbacks.lookup(user_data)
    if handler is None or not event_ptr:
        return
    try:
        event = Event(event_ptr[0])
    except Exception:
        _callbacks.report("reading an event")
        return
    try:
        handler(event)
    except Exception:
        _callbacks.report(f"the {event.type} handler {handler!r}")
    finally:
        event._live = False


_EVENT_TRAMPOLINE = ctypes.cast(_on_event, ctypes.c_void_p)


# ---- inspection -------------------------------------------------------


def dump_tree() -> str:
    """The whole tree as text: id, tag, classes and box of every element."""

    lib = get_library()
    return _read_owned_string(lib.lumen_dump_tree, "dump_tree")


def signals_all() -> dict[str, str]:
    """Every scalar signal as ``name -> value`` text."""

    lib = get_library()
    return _read_kvlist(lib.lumen_signals_all, "signals_all")


def pointer_state() -> PointerState:
    """Where the pointer is and what it holds."""

    s = _ffi.LumenPointerState()
    check(get_library().lumen_pointer_state(ctypes.byref(s)), "pointer_state")
    return PointerState(
        s.x, s.y, bool(s.inside), s.buttons, bool(s.shift), bool(s.ctrl), bool(s.alt),
        bool(s.super_),
    )


def frame_info() -> FrameInfo:
    """The frame counter, the last frame's duration and the layout work
    pending."""

    f = _ffi.LumenFrameInfo()
    check(get_library().lumen_frame_info(ctypes.byref(f)), "frame_info")
    return FrameInfo(f.frame, f.dt_ms, f.dirty_count)
