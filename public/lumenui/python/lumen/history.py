"""The app's page history, as a script's ``history`` namespace has it. Each
call queues a navigation the app resolves on its next tick."""

from __future__ import annotations

from ._lib import check, get_library

__all__ = ["back", "forward", "go"]


def back() -> None:
    """Go one page back. Nothing happens at the start of the history."""

    check(get_library().lumen_history_back(), "history.back")


def forward() -> None:
    """Go one page forward. Nothing happens at the end of the history."""

    check(get_library().lumen_history_forward(), "history.forward")


def go(delta: int) -> None:
    """Move ``delta`` pages through the history; negative goes back."""

    check(get_library().lumen_history_go(int(delta)), "history.go")
