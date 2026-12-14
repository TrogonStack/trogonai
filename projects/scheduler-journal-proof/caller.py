"""Read the pinned compiler's recovery-caller control flow."""

from dataclasses import dataclass


class UnsupportedCaller(ValueError):
    pass


@dataclass(frozen=True)
class Function:
    name: str
    blocks: dict[int, str]

    def successors(self, block):
        raise UnsupportedCaller("caller control flow is not implemented")


def functions(text):
    raise UnsupportedCaller("caller functions are not implemented")
