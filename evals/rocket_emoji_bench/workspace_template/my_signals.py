"""Python wrappers for the Signals in `signals/src/`, one class per Signal.

`MONTE_SIGNAL_MODULES` names this module, so Monte imports it wherever it
reads a Strategy or a signal sampling spec.
"""

from __future__ import annotations

from dataclasses import dataclass

from monte.signals import Signal, register_signal_type


@register_signal_type
@dataclass(frozen=True)
class SpreadBps(Signal):
    """Top-of-book spread in basis points for `instrument`."""

    def __init__(self, instrument: str) -> None:
        super().__init__(name="SpreadBps", params={"instrument": instrument})
