"""Codec: encode Python values into wire `Value` and decode back.

The default `JsonCodec` serializes a Python object to JSON, then base64-url
encodes the bytes (no padding) and stores the result in `Value.data`.

`ProtectedCodec` implements the protected payload envelope. It is configured
per origin and binds every Value to its promise ID and field.
"""

from __future__ import annotations

import base64
import json
import traceback
from abc import ABC, abstractmethod
from collections.abc import Mapping
from typing import Any

from durable_nats_sdk.errors import (
    KeyNotFound,
    ProtectionError,
    UnsupportedEnvelope,
)
from durable_nats_sdk.protection import (
    _aesgcm_class,
    ERROR_KINDS,
    ERROR_HEADER,
    KEY_ALIAS_HEADER,
    OpenedValue,
    OriginProtection,
    PROMISE_FIELDS,
    PayloadProtection,
    SIGNAL_FIELD,
    SealedValue,
    canonical_decode,
    canonical_encode,
    derive_signal_nonce,
    fingerprint_value,
    open_protected_value,
    parse_fingerprint,
    redact_value,
    seal_protected_value,
    validate_tags,
    verify_fingerprint,
)
from durable_nats_sdk.wire import Value

NO_VALUE = object()

LIFECYCLE_STATES = frozenset({"rejected_timedout", "rejected_canceled"})


def is_empty_value(value: Value | None) -> bool:
    """Return whether a Value is the protocol's empty marker."""
    return isinstance(value, Value) and value.data is None and not value.headers


def is_lifecycle_settlement(state: str, value: Value | None) -> bool:
    """Return whether a settlement is an engine lifecycle outcome.

    Engine timeout and cancellation settlements carry an empty Value. They
    are lifecycle outcomes, not application failures, and must never be
    decoded as protected payloads.
    """
    return state in LIFECYCLE_STATES and is_empty_value(value)


def _has_failure_shape(value: Any) -> bool:
    return (
        isinstance(value, Mapping)
        and isinstance(value.get("name"), str)
        and isinstance(value.get("message"), str)
    )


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

    protected = False

    @abstractmethod
    def encode(
        self,
        value: Any,
        *,
        promise_id: str | None = None,
        field: str | None = None,
        origin: str | None = None,
        headers: Mapping[str, str] | None = None,
        outcome: str | None = None,
        signal_binding: bytes | None = None,
    ) -> Value:
        """Encode a Python value into a wire `Value`."""

    @abstractmethod
    def decode(
        self,
        value: Value,
        *,
        promise_id: str | None = None,
        field: str | None = None,
        origin: str | None = None,
        outcome: str | None = None,
        signal_binding: bytes | None = None,
    ) -> Any:
        """Decode a wire `Value` back into a Python value."""

    def encode_failure(
        self,
        failure: Any,
        *,
        error_kind: str = "application",
        promise_id: str | None = None,
        field: str | None = None,
        origin: str | None = None,
    ) -> Value:
        return self.encode(failure, promise_id=promise_id, field=field, origin=origin)

    def fingerprint(self, arguments: Any, *, alias: str | None = None) -> str:
        from durable_nats_sdk.journal import args_digest

        return args_digest(JsonCodec.canonical_bytes(arguments))

    def verify_fingerprint(self, recorded: str, arguments: Any) -> bool:
        return recorded == self.fingerprint(arguments)

    def fingerprint_alias(self, value: object) -> str:
        raise NotImplementedError

    def failure_object(self, failure: Any) -> dict[str, Any]:
        return {"name": type(failure).__name__, "message": str(failure)}

    def validate_tags(self, tags: Mapping[str, str] | None) -> None:
        return None

    def redact(self, value: object, *, field: str | None = None) -> dict[str, Any]:
        return redact_value(value, field_name=field)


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

    def encode(
        self,
        value: Any,
        *,
        promise_id: str | None = None,
        field: str | None = None,
        origin: str | None = None,
        headers: Mapping[str, str] | None = None,
        outcome: str | None = None,
        signal_binding: bytes | None = None,
    ) -> Value:
        raw = json.dumps(value, separators=(",", ":")).encode("utf-8")
        if self._encryptor is not None:
            raw = self._encryptor.encrypt(raw)
        return Value(
            headers=dict(headers) if headers is not None else None,
            data=_b64_encode(raw),
        )

    def decode(
        self,
        value: Value,
        *,
        promise_id: str | None = None,
        field: str | None = None,
        origin: str | None = None,
        outcome: str | None = None,
        signal_binding: bytes | None = None,
    ) -> Any:
        if (value.headers or {}).get(KEY_ALIAS_HEADER) is not None:
            raise UnsupportedEnvelope(
                "protection_not_configured",
                origin=origin,
                field=field,
                promise_id=promise_id,
            )
        if value.data is None:
            return None
        raw = _b64_decode(value.data)
        if self._encryptor is not None:
            raw = self._encryptor.decrypt(raw)
        return json.loads(raw.decode("utf-8"))


class ProtectedCodec(Codec):
    """Codec implementing the protected payload envelope for one origin."""

    protected = True

    def __init__(self, origin: str, protection: PayloadProtection) -> None:
        if isinstance(protection, Mapping):
            protection = PayloadProtection.from_mapping(protection)
        if not isinstance(protection, PayloadProtection):
            raise TypeError("protection must be a PayloadProtection")
        _aesgcm_class()
        self._origin = origin
        self._protection = protection
        self._origin_protection: OriginProtection = protection.for_origin(origin)

    @property
    def origin(self) -> str:
        return self._origin

    @property
    def current_alias(self) -> str:
        return self._origin_protection.current

    @property
    def failure_stacks(self) -> bool:
        return self._protection.failure_stacks

    def __repr__(self) -> str:
        aliases = ", ".join(sorted(self._origin_protection.keys))
        return f"ProtectedCodec(origin={self._origin!r}, current={self.current_alias!r}, aliases=[{aliases}])"

    __str__ = __repr__

    def _context(
        self,
        promise_id: str | None,
        field: str | None,
        origin: str | None,
        signal_binding: bytes | None = None,
    ) -> tuple[str, str, str]:
        resolved_origin = self._resolve_origin(
            origin, field=field, promise_id=promise_id
        )
        if not isinstance(promise_id, str) or not promise_id:
            raise UnsupportedEnvelope(
                "invalid_value",
                origin=resolved_origin,
                field=field,
                promise_id=promise_id,
            )
        if field == SIGNAL_FIELD:
            if signal_binding is None:
                raise UnsupportedEnvelope(
                    "invalid_field",
                    origin=resolved_origin,
                    field=field,
                    promise_id=promise_id,
                )
        elif field in PROMISE_FIELDS:
            if signal_binding is not None:
                raise UnsupportedEnvelope(
                    "invalid_field",
                    origin=resolved_origin,
                    field=field,
                    promise_id=promise_id,
                )
        else:
            raise UnsupportedEnvelope(
                "invalid_field",
                origin=resolved_origin,
                field=field,
                promise_id=promise_id,
            )
        return resolved_origin, promise_id, field

    def _decode_context(
        self,
        promise_id: str | None,
        field: str | None,
        origin: str | None,
    ) -> tuple[str, str, str | None]:
        resolved_origin = self._resolve_origin(
            origin, field=field, promise_id=promise_id
        )
        if not isinstance(promise_id, str) or not promise_id:
            raise UnsupportedEnvelope(
                "invalid_value",
                origin=resolved_origin,
                field=field,
                promise_id=promise_id,
            )
        return resolved_origin, promise_id, field

    def _resolve_origin(
        self,
        origin: str | None,
        *,
        field: str | None,
        promise_id: str | None,
    ) -> str:
        if origin is not None and origin != self._origin:
            raise UnsupportedEnvelope(
                "invalid_value",
                origin=self._origin,
                field=field,
                promise_id=promise_id,
            )
        return self._origin

    def _current_key(self) -> tuple[str, Any]:
        alias = self._origin_protection.current
        entry = self._origin_protection.keys.get(alias)
        if entry is None or entry.read_only:
            raise KeyNotFound("key_not_found", alias=alias, origin=self._origin)
        return alias, entry

    def _write_headers(
        self,
        headers: Mapping[str, str] | None,
        *,
        field: str,
        outcome: str | None,
        alias: str,
    ) -> dict[str, str]:
        supplied = dict(headers or {})
        for name, value in supplied.items():
            if not isinstance(name, str) or not isinstance(value, str):
                raise UnsupportedEnvelope(
                    "invalid_headers", alias=alias, origin=self._origin, field=field
                )
            if name == KEY_ALIAS_HEADER:
                if value != alias:
                    raise UnsupportedEnvelope(
                        "forbidden_clear_metadata",
                        alias=alias,
                        origin=self._origin,
                        field=field,
                    )
                continue
            if name == ERROR_HEADER:
                if value not in ERROR_KINDS:
                    raise UnsupportedEnvelope(
                        "forbidden_clear_metadata",
                        alias=alias,
                        origin=self._origin,
                        field=field,
                    )
                if field == "param" or outcome == "resolved":
                    raise UnsupportedEnvelope(
                        "forbidden_clear_metadata",
                        alias=alias,
                        origin=self._origin,
                        field=field,
                    )
                continue
            raise UnsupportedEnvelope(
                "forbidden_clear_metadata",
                alias=alias,
                origin=self._origin,
                field=field,
            )
        if outcome == "rejected" and ERROR_HEADER not in supplied:
            raise UnsupportedEnvelope(
                "forbidden_clear_metadata",
                alias=alias,
                origin=self._origin,
                field=field,
            )
        return supplied

    def encode(
        self,
        value: Any,
        *,
        promise_id: str | None = None,
        field: str | None = None,
        origin: str | None = None,
        headers: Mapping[str, str] | None = None,
        outcome: str | None = None,
        signal_binding: bytes | None = None,
    ) -> Value:
        origin, promise_id, field = self._context(
            promise_id, field, origin, signal_binding
        )
        alias, entry = self._current_key()
        extra = self._write_headers(
            headers, field=field, outcome=outcome, alias=alias
        )
        if outcome == "rejected" and not _has_failure_shape(value):
            raise UnsupportedEnvelope(
                "invalid_plaintext",
                alias=alias,
                origin=origin,
                field=field,
                promise_id=promise_id,
            )
        try:
            plaintext = canonical_encode(value)
        except (TypeError, ValueError, OverflowError, RecursionError):
            raise UnsupportedEnvelope(
                "invalid_plaintext",
                alias=alias,
                origin=origin,
                field=field,
                promise_id=promise_id,
            ) from None
        if field == SIGNAL_FIELD:
            nonce = derive_signal_nonce(
                alias=alias,
                origin=origin,
                signal_binding=signal_binding,
                plaintext=plaintext,
                fingerprint_key=entry.fingerprint_key,
            )
        else:
            nonce = _random_nonce()
        sealed = seal_protected_value(
            plaintext=plaintext,
            origin=origin,
            promise_id=promise_id,
            field_name=field,
            alias=alias,
            encryption_key=entry.encryption_key,
            nonce=nonce,
            extra_headers=extra,
            signal_binding=signal_binding,
        )
        return sealed.value

    def decode(
        self,
        value: Value,
        *,
        promise_id: str | None = None,
        field: str | None = None,
        origin: str | None = None,
        outcome: str | None = None,
        signal_binding: bytes | None = None,
    ) -> Any:
        origin, promise_id, field = self._decode_context(
            promise_id, field, origin
        )
        opened = open_protected_value(
            value,
            origin=origin,
            promise_id=promise_id,
            field_name=field,
            keyring=self._origin_protection.keys,
            outcome=outcome,
            signal_binding=signal_binding,
        )
        try:
            decoded = canonical_decode(opened.plaintext)
        except (
            TypeError,
            ValueError,
            UnicodeDecodeError,
            OverflowError,
            RecursionError,
        ):
            raise UnsupportedEnvelope(
                "invalid_plaintext",
                alias=opened.alias,
                origin=origin,
                field=field,
                promise_id=promise_id,
            ) from None
        if outcome == "rejected" and not _has_failure_shape(decoded):
            raise UnsupportedEnvelope(
                "invalid_plaintext",
                alias=opened.alias,
                origin=origin,
                field=field,
                promise_id=promise_id,
            )
        return decoded

    def encode_failure(
        self,
        failure: Any,
        *,
        error_kind: str = "application",
        promise_id: str | None = None,
        field: str | None = None,
        origin: str | None = None,
    ) -> Value:
        origin, promise_id, field = self._context(promise_id, field, origin)
        if error_kind not in ERROR_KINDS:
            raise UnsupportedEnvelope(
                "forbidden_clear_metadata",
                origin=origin,
                field=field,
                promise_id=promise_id,
            )
        try:
            logical = self._failure_object(failure)
        except ProtectionError:
            raise
        except Exception:  # noqa: BLE001
            raise UnsupportedEnvelope(
                "invalid_plaintext",
                origin=origin,
                field=field,
                promise_id=promise_id,
            ) from None
        return self.encode(
            logical,
            promise_id=promise_id,
            field=field,
            origin=origin,
            headers={ERROR_HEADER: error_kind},
            outcome="rejected",
        )

    def failure_object(self, failure: Any) -> dict[str, Any]:
        try:
            return self._failure_object(failure)
        except ProtectionError:
            raise
        except Exception:  # noqa: BLE001
            raise UnsupportedEnvelope(
                "invalid_plaintext", origin=self._origin
            ) from None

    def _failure_object(
        self, failure: Any, seen: set[int] | None = None
    ) -> dict[str, Any]:
        if isinstance(failure, BaseException):
            if seen is None:
                seen = set()
            if id(failure) in seen:
                return {
                    "name": type(failure).__name__,
                    "message": str(failure),
                }
            seen.add(id(failure))
            result: dict[str, Any] = {
                "name": type(failure).__name__,
                "message": str(failure),
            }
            if failure.__cause__ is not None:
                result["cause"] = self._failure_object(
                    failure.__cause__, seen
                )
            if self.failure_stacks:
                result["stack"] = "".join(
                    traceback.format_exception(
                        type(failure), failure, failure.__traceback__
                    )
                )
            return result
        if isinstance(failure, Mapping):
            name = failure.get("name")
            message = failure.get("message")
            if isinstance(name, str) and isinstance(message, str):
                if seen is None:
                    seen = set()
                if id(failure) in seen:
                    return {"name": name, "message": message}
                seen.add(id(failure))
                result = dict(failure)
                if "cause" in result:
                    result["cause"] = self._failure_cause(
                        result["cause"], seen
                    )
                if not self.failure_stacks:
                    result.pop("stack", None)
                return result
            return {
                "name": type(failure).__name__,
                "message": str(failure),
                "detail": failure,
            }
        if isinstance(failure, str):
            return {"name": "Error", "message": failure}
        result = {"name": type(failure).__name__, "message": str(failure)}
        try:
            canonical_encode(failure)
        except (TypeError, ValueError, OverflowError):
            pass
        else:
            result["detail"] = failure
        return result

    def _failure_cause(
        self, cause: Any, seen: set[int] | None = None
    ) -> Any:
        if isinstance(cause, BaseException):
            return self._failure_object(cause, seen)
        if isinstance(cause, Mapping):
            if seen is None:
                seen = set()
            if id(cause) in seen:
                name = cause.get("name")
                message = cause.get("message")
                if isinstance(name, str) and isinstance(message, str):
                    return {"name": name, "message": message}
                return {}
            seen.add(id(cause))
            result = dict(cause)
            if "cause" in result:
                result["cause"] = self._failure_cause(result["cause"], seen)
            if not self.failure_stacks:
                result.pop("stack", None)
            return result
        return cause

    def fingerprint(self, arguments: Any, *, alias: str | None = None) -> str:
        current, entry = self._current_key()
        alias = alias or current
        entry = self._origin_protection.keys.get(alias)
        if entry is None:
            raise KeyNotFound("key_not_found", alias=alias, origin=self._origin)
        return fingerprint_value(
            arguments,
            alias=alias,
            origin=self._origin,
            fingerprint_key=entry.fingerprint_key,
        )

    def fingerprint_alias(self, value: object) -> str:
        alias, _ = parse_fingerprint(
            value,
            origin=self._origin,
            keyring=self._origin_protection.keys,
        )
        return alias

    def verify_fingerprint(self, recorded: str, arguments: Any) -> bool:
        return verify_fingerprint(
            recorded,
            arguments,
            origin=self._origin,
            keyring=self._origin_protection.keys,
        )

    def validate_tags(self, tags: Mapping[str, str] | None) -> None:
        validate_tags(
            tags,
            origin=self._origin,
            keyring=self._origin_protection.keys,
        )

    def open(
        self,
        value: object,
        *,
        promise_id: str,
        field: str,
        origin: str | None = None,
        outcome: str | None = None,
        signal_binding: bytes | None = None,
    ) -> OpenedValue:
        resolved_origin = self._resolve_origin(
            origin, field=field, promise_id=promise_id
        )
        return open_protected_value(
            value,
            origin=resolved_origin,
            promise_id=promise_id,
            field_name=field,
            keyring=self._origin_protection.keys,
            outcome=outcome,
            signal_binding=signal_binding,
        )

    def seal_bytes(
        self,
        plaintext: bytes,
        *,
        promise_id: str,
        field: str,
        nonce: bytes,
        alias: str | None = None,
        origin: str | None = None,
        extra_headers: Mapping[str, str] | None = None,
        signal_binding: bytes | None = None,
    ) -> SealedValue:
        resolved_origin = self._resolve_origin(
            origin, field=field, promise_id=promise_id
        )
        selected = alias or self._origin_protection.current
        if selected != self._origin_protection.current:
            raise KeyNotFound(
                "key_not_found", alias=selected, origin=self._origin
            )
        entry = self._origin_protection.keys.get(selected)
        if entry is None or entry.read_only:
            raise KeyNotFound("key_not_found", alias=selected, origin=self._origin)
        return seal_protected_value(
            plaintext=plaintext,
            origin=resolved_origin,
            promise_id=promise_id,
            field_name=field,
            alias=selected,
            encryption_key=entry.encryption_key,
            nonce=nonce,
            extra_headers=extra_headers,
            signal_binding=signal_binding,
        )


def _random_nonce() -> bytes:
    import os

    return os.urandom(12)


def encode_with_context(
    codec: Codec,
    value: Any,
    *,
    promise_id: str | None = None,
    field: str | None = None,
    origin: str | None = None,
    headers: Mapping[str, str] | None = None,
    outcome: str | None = None,
) -> Value:
    """Encode through a configured codec without breaking legacy codecs."""
    if getattr(codec, "protected", False):
        return codec.encode(
            value,
            promise_id=promise_id,
            field=field,
            origin=origin,
            headers=headers,
            outcome=outcome,
        )
    encoded = codec.encode(value)
    if headers:
        encoded = encoded.model_copy(update={"headers": dict(headers)})
    return encoded


def decode_with_context(
    codec: Codec,
    value: Value,
    *,
    promise_id: str | None = None,
    field: str | None = None,
    origin: str | None = None,
    outcome: str | None = None,
) -> Any:
    """Decode through a configured codec without breaking legacy codecs."""
    if getattr(codec, "protected", False):
        return codec.decode(
            value,
            promise_id=promise_id,
            field=field,
            origin=origin,
            outcome=outcome,
        )
    return codec.decode(value)


def failure_with_context(
    codec: Codec,
    failure: Any,
    *,
    error_kind: str = "application",
    promise_id: str | None = None,
    field: str | None = None,
    origin: str | None = None,
) -> Value:
    """Encode a failure using the protected shape when configured."""
    if getattr(codec, "protected", False):
        return codec.encode_failure(
            failure,
            error_kind=error_kind,
            promise_id=promise_id,
            field=field,
            origin=origin,
        )
    if isinstance(failure, BaseException):
        failure = str(failure)
    return codec.encode(failure)


def protected_failure_summary(failure: Any) -> str:
    """Render a protected failure without stacks or secondary fields."""
    if isinstance(failure, Mapping):
        name = failure.get("name")
        message = failure.get("message")
        if isinstance(name, str) and isinstance(message, str):
            return f"{name}: {message}"
    return "protected failure"
