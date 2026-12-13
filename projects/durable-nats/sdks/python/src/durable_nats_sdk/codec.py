"""Codec: encode Python values into wire `Value` and decode back.

The default `JsonCodec` serializes a Python object to JSON, then base64-url
encodes the bytes (no padding) and stores the result in `Value.data`.

An optional `Encryptor` can be layered on top for at-rest encryption of
promise param/value payloads.
"""

from __future__ import annotations

import base64
import json
from abc import ABC, abstractmethod
from typing import Any

from durable_nats_sdk.wire import Value


def _b64_encode(raw: bytes) -> str:
    """Base64-url encode with no padding (matches Rust URL_SAFE_NO_PAD)."""
    return base64.urlsafe_b64encode(raw).rstrip(b"=").decode()


def _b64_decode(s: str) -> bytes:
    """Base64-url decode, adding back padding as needed."""
    padding = (4 - len(s) % 4) % 4
    return base64.urlsafe_b64decode(s + "=" * padding)


class Encryptor(ABC):
    """Abstract encryptor for promise payload encryption."""

    @abstractmethod
    def encrypt(self, data: bytes) -> bytes:
        """Encrypt raw bytes, returning ciphertext."""

    @abstractmethod
    def decrypt(self, data: bytes) -> bytes:
        """Decrypt ciphertext, returning plaintext bytes."""


class Codec(ABC):
    """Abstract codec: Python value <-> wire `Value`."""

    @abstractmethod
    def encode(self, value: Any) -> Value:
        """Encode a Python value into a wire `Value`."""

    @abstractmethod
    def decode(self, v: Value) -> Any:
        """Decode a wire `Value` back into a Python value."""


class JsonCodec(Codec):
    """JSON-then-base64-url-nopad codec with optional encryption.

    Encode path: `value` -> `json.dumps` -> UTF-8 bytes [-> encrypt] -> base64-url-nopad -> `Value.data`
    Decode path: `Value.data` -> base64 decode [-> decrypt] -> UTF-8 string -> `json.loads` -> value
    """

    def __init__(self, encryptor: Encryptor | None = None) -> None:
        self._encryptor = encryptor

    @staticmethod
    def canonical_bytes(value: Any) -> bytes:
        """Plaintext JSON with sorted keys, stable for equal values; used for argument digests."""
        return json.dumps(value, separators=(",", ":"), sort_keys=True).encode("utf-8")

    def encode(self, value: Any) -> Value:
        raw = json.dumps(value, separators=(",", ":")).encode("utf-8")
        if self._encryptor is not None:
            raw = self._encryptor.encrypt(raw)
        return Value(data=_b64_encode(raw))

    def decode(self, v: Value) -> Any:
        if v.data is None:
            return None
        raw = _b64_decode(v.data)
        if self._encryptor is not None:
            raw = self._encryptor.decrypt(raw)
        return json.loads(raw.decode("utf-8"))
