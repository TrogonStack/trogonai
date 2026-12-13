"""Protected payload envelope, canonical values, and keyring configuration."""

from __future__ import annotations

import base64
import binascii
import hashlib
import hmac
import json
import math
import re
import struct
from collections.abc import Iterable, Mapping
from dataclasses import dataclass, field
from types import MappingProxyType
from typing import Any
from urllib.parse import urlsplit

from durable_nats_sdk.errors import (
    AuthenticationFailed,
    KeyNotFound,
    ProtectionDependencyError,
    UnsupportedEnvelope,
)
from durable_nats_sdk.wire import Value

ENVELOPE_VERSION = 1
ENVELOPE_ALGORITHM = "A256GCM"
SIGNAL_FIELD = "signal"
PROMISE_FIELDS = frozenset({"param", "value"})
KEY_ALIAS_HEADER = "durable-nats:key-alias"
ERROR_HEADER = "workflow:error"
ALIAS_PATTERN = re.compile(r"[A-Za-z0-9][A-Za-z0-9._~-]{0,63}\Z")
ERROR_KINDS = frozenset(
    {
        "application",
        "interrupted",
        "invalid_input",
        "payload_too_large",
        "retry_policy_mismatch",
        "decode_failed",
        "protection_failed",
    }
)
ALLOWED_TAGS = frozenset(
    {
        "workflow:target",
        "workflow:invoke",
        "workflow:fn",
        "workflow:fn-version",
        "workflow:origin",
        "workflow:parent",
        "workflow:run",
        "workflow:branch",
        "workflow:prefix",
        "workflow:schedule",
        "workflow:timer",
        "workflow:delay",
        "workflow:external",
        "workflow:scope",
        "workflow:version",
        "workflow:marker",
        "workflow:args",
        "workflow:compensation",
        "workflow:compensation-action",
        "workflow:compensation-idempotent",
        "workflow:compensation-retry",
    }
)
_MAX_SAFE_INTEGER = 2**53 - 1
_U32_MAX = 2**32 - 1
_B64URL = re.compile(r"[A-Za-z0-9_-]*\Z")
_ENVELOPE = re.compile(
    r'\{"v":(0|[1-9][0-9]*),"alg":"([A-Za-z0-9-]+)",'
    r'"nonce":"([A-Za-z0-9_-]*)","ciphertext":"([A-Za-z0-9_-]*)",'
    r'"tag":"([A-Za-z0-9_-]*)"\}\Z'
)
_FUNCTION_VERSION = re.compile(r"[A-Za-z0-9_-]{1,64}\Z")


def _b64_encode(raw: bytes) -> str:
    return base64.urlsafe_b64encode(raw).rstrip(b"=").decode("ascii")


def _b64_decode(
    value: str,
    reason: str,
    *,
    alias: str | None = None,
    origin: str | None = None,
    field_name: str | None = None,
    promise_id: str | None = None,
) -> bytes:
    def fail() -> UnsupportedEnvelope:
        return UnsupportedEnvelope(
            reason,
            alias=alias,
            origin=origin,
            field=field_name,
            promise_id=promise_id,
        )

    if not isinstance(value, str) or _B64URL.fullmatch(value) is None:
        raise fail()
    try:
        raw = base64.b64decode(
            value + "=" * ((4 - len(value) % 4) % 4),
            altchars=b"-_",
            validate=True,
        )
    except (binascii.Error, ValueError):
        raise fail() from None
    if _b64_encode(raw) != value:
        raise fail()
    return raw


def _utf8(value: str) -> bytes:
    return value.encode("utf-8")


def _u32(value: int) -> bytes:
    if (
        isinstance(value, bool)
        or not isinstance(value, int)
        or not 0 <= value <= _U32_MAX
    ):
        raise ValueError("u32 value out of range")
    return struct.pack(">I", value)


def _field(raw: bytes) -> bytes:
    return _u32(len(raw)) + raw


def make_signal_binding(inbox: str, signal: str, message_id: str) -> bytes:
    """Build the authenticated identity for one signal payload."""
    for label, value in (
        ("inbox", inbox),
        ("signal", signal),
        ("messageId", message_id),
    ):
        if not isinstance(value, str):
            raise TypeError(f"{label} must be a string")
    return b"".join(
        (
            _field(_utf8(inbox)),
            _field(_utf8(signal)),
            _field(_utf8(message_id)),
        )
    )


def make_aad(
    *,
    alias: str,
    version: int,
    algorithm: str,
    origin: str,
    promise_id: str | None = None,
    field_name: str,
    signal_binding: bytes | None = None,
) -> bytes:
    """Build the length-prefixed associated data for one Value.

    Promise Values bind the slot to UTF8(promise_id). Signal payloads pass a
    `signal_binding` and use field_name "signal", so the same slot holds
    field(signal_binding) instead.
    """
    if field_name == SIGNAL_FIELD:
        if signal_binding is None:
            raise ValueError("signal binding required for a signal payload")
        binding = _field(signal_binding)
    else:
        if signal_binding is not None:
            raise ValueError("signal binding requires the signal field")
        if not isinstance(promise_id, str):
            raise ValueError("promise_id required for a promise Value")
        binding = _field(_utf8(promise_id))
    return b"".join(
        (
            b"DNP1",
            _u32(version),
            _field(_utf8(alias)),
            _field(_utf8(algorithm)),
            _field(_utf8(origin)),
            binding,
            _field(_utf8(field_name)),
        )
    )


def derive_signal_nonce(
    *,
    alias: str,
    origin: str,
    signal_binding: bytes,
    plaintext: bytes,
    fingerprint_key: bytes,
) -> bytes:
    """Derive the synthetic nonce for one protected signal payload."""
    aad = make_aad(
        alias=alias,
        version=ENVELOPE_VERSION,
        algorithm=ENVELOPE_ALGORITHM,
        origin=origin,
        field_name=SIGNAL_FIELD,
        signal_binding=signal_binding,
    )
    message = b"".join(
        (
            b"DNS1",
            _u32(1),
            _field(aad),
            _field(plaintext),
        )
    )
    return hmac.new(fingerprint_key, message, hashlib.sha256).digest()[:12]


class _CanonicalReader:
    def __init__(self, raw: bytes) -> None:
        self.raw = raw
        self.offset = 0

    def take(self, length: int) -> bytes:
        if length < 0 or self.offset + length > len(self.raw):
            raise ValueError("truncated canonical value")
        result = self.raw[self.offset : self.offset + length]
        self.offset += length
        return result

    def byte(self) -> int:
        return self.take(1)[0]

    def length(self) -> int:
        return struct.unpack(">I", self.take(4))[0]

    def string(self) -> str:
        return self.take(self.length()).decode("utf-8")

    def value(self) -> Any:
        tag = self.byte()
        if tag == 0x00:
            return None
        if tag == 0x01:
            return False
        if tag == 0x02:
            return True
        if tag == 0x03:
            raw = self.take(8)
            value = struct.unpack(">d", raw)[0]
            if not (-float("inf") < value < float("inf")):
                raise ValueError("non-finite number")
            if value == 0.0 and raw[0] & 0x80:
                raise ValueError("non-canonical negative zero")
            if value.is_integer():
                if abs(value) > _MAX_SAFE_INTEGER:
                    raise ValueError("unsafe integer")
                return int(value)
            return value
        if tag == 0x04:
            return self.string()
        if tag == 0x05:
            return [self.value() for _ in range(self.length())]
        if tag == 0x06:
            result: dict[str, Any] = {}
            previous: bytes | None = None
            for _ in range(self.length()):
                key_raw = self.take(self.length())
                if previous is not None and previous >= key_raw:
                    raise ValueError("non-canonical object key order")
                previous = key_raw
                key = key_raw.decode("utf-8")
                if key in result:
                    raise ValueError("duplicate object key")
                result[key] = self.value()
            return result
        raise ValueError("unknown canonical value tag")


def canonical_encode(value: Any) -> bytes:
    """Encode a JSON-compatible value with the contract's canonical form."""
    if value is None:
        return b"\x00"
    if value is False:
        return b"\x01"
    if value is True:
        return b"\x02"
    if isinstance(value, (int, float)) and not isinstance(value, bool):
        if isinstance(value, int):
            if abs(value) > _MAX_SAFE_INTEGER:
                raise ValueError("unsafe integer")
            number = float(value)
        else:
            if not (-float("inf") < value < float("inf")):
                raise ValueError("non-finite number")
            if value.is_integer() and abs(value) > _MAX_SAFE_INTEGER:
                raise ValueError("unsafe integer")
            number = 0.0 if value == 0.0 else value
        return b"\x03" + struct.pack(">d", number)
    if isinstance(value, str):
        encoded = _utf8(value)
        return b"\x04" + _field(encoded)
    if isinstance(value, (list, tuple)):
        return (
            b"\x05"
            + _u32(len(value))
            + b"".join(canonical_encode(entry) for entry in value)
        )
    if isinstance(value, Mapping):
        entries: list[tuple[bytes, Any]] = []
        for key, entry in value.items():
            if not isinstance(key, str):
                raise TypeError("object keys must be strings")
            entries.append((_utf8(key), entry))
        entries.sort(key=lambda item: item[0])
        for index in range(1, len(entries)):
            if entries[index - 1][0] == entries[index][0]:
                raise ValueError("duplicate object key")
        encoded = [b"\x06", _u32(len(entries))]
        for key, entry in entries:
            encoded.extend((_field(key), canonical_encode(entry)))
        return b"".join(encoded)
    raise TypeError("value is not JSON-compatible")


def canonical_decode(raw: bytes) -> Any:
    """Decode the contract's canonical value encoding strictly."""
    reader = _CanonicalReader(raw)
    value = reader.value()
    if reader.offset != len(raw):
        raise ValueError("trailing canonical data")
    return value


def _validate_alias(alias: str) -> bool:
    return isinstance(alias, str) and ALIAS_PATTERN.fullmatch(alias) is not None


def _decode_key(value: object, label: str) -> bytes:
    if isinstance(value, str):
        if _B64URL.fullmatch(value) is None:
            raise ValueError(f"{label} must be base64url without padding")
        try:
            decoded = base64.b64decode(
                value + "=" * ((4 - len(value) % 4) % 4),
                altchars=b"-_",
                validate=True,
            )
        except (binascii.Error, ValueError):
            raise ValueError(f"{label} must be base64url without padding") from None
        if _b64_encode(decoded) != value:
            raise ValueError(f"{label} must be base64url without padding")
        return decoded
    if isinstance(value, (bytes, bytearray, memoryview)):
        return bytes(value)
    raise ValueError(f"{label} must be bytes or base64url text")


@dataclass(frozen=True)
class KeyEntry:
    """One keyring entry. Key bytes are excluded from representations."""

    encryption_key: bytes = field(repr=False)
    fingerprint_key: bytes = field(repr=False)
    read_only: bool = False

    def __post_init__(self) -> None:
        if not isinstance(
            self.encryption_key, (bytes, bytearray, memoryview)
        ) or not isinstance(self.fingerprint_key, (bytes, bytearray, memoryview)):
            raise ValueError("protection keys must be bytes")  # noqa: TRY004
        encryption_key = bytes(self.encryption_key)
        fingerprint_key = bytes(self.fingerprint_key)
        if len(encryption_key) != 32 or len(fingerprint_key) != 32:
            raise ValueError("protection keys must be exactly 32 bytes")
        if hmac.compare_digest(encryption_key, fingerprint_key):
            raise ValueError("encryption and fingerprint keys must differ")
        if not isinstance(self.read_only, bool):
            raise ValueError("readOnly must be a boolean")
        object.__setattr__(self, "encryption_key", encryption_key)
        object.__setattr__(self, "fingerprint_key", fingerprint_key)

    def __repr__(self) -> str:
        return f"KeyEntry(read_only={self.read_only!r})"

    __str__ = __repr__


@dataclass(frozen=True)
class OriginProtection:
    """Validated keyring for one origin."""

    current: str
    keys: Mapping[str, KeyEntry]

    def __post_init__(self) -> None:
        if not _validate_alias(self.current):
            raise ValueError("current key alias is invalid")
        normalized: dict[str, KeyEntry] = {}
        for alias, entry in self.keys.items():
            if not _validate_alias(alias):
                raise ValueError("key alias is invalid")
            if isinstance(entry, Mapping):
                entry = _key_entry_from_mapping(entry)
            if not isinstance(entry, KeyEntry):
                raise ValueError("key entry is invalid")
            normalized[alias] = entry
        if self.current not in normalized:
            raise ValueError("current key alias is missing from the keyring")
        writable = [alias for alias, entry in normalized.items() if not entry.read_only]
        if writable != [self.current]:
            raise ValueError("exactly one current writable key is required")
        object.__setattr__(self, "keys", MappingProxyType(dict(normalized)))

    def __repr__(self) -> str:
        aliases = ", ".join(sorted(self.keys))
        return f"OriginProtection(current={self.current!r}, aliases=[{aliases}])"

    __str__ = __repr__


def _key_entry_from_mapping(value: Mapping[str, Any]) -> KeyEntry:
    encryption = value.get("encryptionKey", value.get("encryption_key"))
    fingerprint = value.get("fingerprintKey", value.get("fingerprint_key"))
    read_only = value.get("readOnly", value.get("read_only", False))
    return KeyEntry(
        encryption_key=_decode_key(encryption, "encryptionKey"),
        fingerprint_key=_decode_key(fingerprint, "fingerprintKey"),
        read_only=read_only,
    )


@dataclass(frozen=True)
class PayloadProtection:
    """Public payload-protection configuration.

    ``origins`` maps the routing origin to its keyring. Key material is never
    included in ``repr`` or ``str`` output.
    """

    origins: Mapping[str, OriginProtection]
    failure_stacks: bool = False

    def __post_init__(self) -> None:
        if not isinstance(self.origins, Mapping) or not self.origins:
            raise ValueError("payload protection requires at least one origin")
        normalized: dict[str, OriginProtection] = {}
        for origin, protection in self.origins.items():
            if not isinstance(origin, str) or not origin:
                raise ValueError("origin must be a non-empty string")
            if isinstance(protection, Mapping):
                current = protection.get("current")
                keys = protection.get("keys")
                if not isinstance(current, str) or not isinstance(keys, Mapping):
                    raise ValueError("origin protection requires current and keys")
                protection = OriginProtection(current=current, keys=keys)
            if not isinstance(protection, OriginProtection):
                raise ValueError("origin protection is invalid")
            normalized[origin] = protection
        if not isinstance(self.failure_stacks, bool):
            raise ValueError("failureStacks must be a boolean")
        object.__setattr__(self, "origins", MappingProxyType(dict(normalized)))

    @classmethod
    def from_mapping(cls, value: Mapping[str, Any]) -> "PayloadProtection":
        if not isinstance(value, Mapping):
            raise ValueError("payload protection must be an object")
        raw_origins = value.get("origins")
        if raw_origins is None:
            raw_origins = {
                key: item
                for key, item in value.items()
                if key not in ("failureStacks", "failure_stacks")
            }
        if not isinstance(raw_origins, Mapping):
            raise ValueError("origins must be an object")
        failure_stacks = value.get("failureStacks", value.get("failure_stacks", False))
        return cls(origins=raw_origins, failure_stacks=failure_stacks)

    def for_origin(self, origin: str) -> OriginProtection:
        try:
            return self.origins[origin]
        except KeyError:
            raise ValueError(
                f"payload protection is not configured for origin {origin!r}"
            ) from None

    def __repr__(self) -> str:
        origins = ", ".join(sorted(self.origins))
        return f"PayloadProtection(origins=[{origins}], failure_stacks={self.failure_stacks!r})"

    __str__ = __repr__


@dataclass(frozen=True)
class SealedValue:
    value: Value
    envelope: dict[str, Any]
    aad: bytes


@dataclass(frozen=True)
class OpenedValue:
    alias: str
    envelope: dict[str, Any]
    plaintext: bytes
    aad: bytes


def _envelope_bytes(envelope: Mapping[str, Any]) -> bytes:
    return (
        f'{{"v":{envelope["v"]},"alg":{json.dumps(envelope["alg"])},'
        f'"nonce":{json.dumps(envelope["nonce"])},'
        f'"ciphertext":{json.dumps(envelope["ciphertext"])},'
        f'"tag":{json.dumps(envelope["tag"])}}}'
    ).encode("utf-8")


def _parse_envelope(
    data: str,
    *,
    alias: str,
    origin: str,
    field_name: str,
    promise_id: str,
) -> dict[str, Any]:
    raw = _b64_decode(
        data,
        "invalid_envelope_encoding",
        alias=alias,
        origin=origin,
        field_name=field_name,
        promise_id=promise_id,
    )

    def malformed() -> UnsupportedEnvelope:
        return UnsupportedEnvelope(
            "malformed_envelope",
            alias=alias,
            origin=origin,
            field=field_name,
            promise_id=promise_id,
        )

    try:
        text = raw.decode("utf-8")
    except UnicodeDecodeError:
        raise malformed() from None
    match = _ENVELOPE.fullmatch(text)
    if match is None:
        raise malformed()
    raw_version = match.group(1)
    if len(raw_version) > len(str(_MAX_SAFE_INTEGER)):
        raise malformed()
    version = int(raw_version)
    if version > _MAX_SAFE_INTEGER:
        raise malformed()
    return {
        "v": version,
        "alg": match.group(2),
        "nonce": match.group(3),
        "ciphertext": match.group(4),
        "tag": match.group(5),
    }


def _validated_headers(
    value: object,
    *,
    origin: str,
    field_name: str | None,
    promise_id: str | None,
) -> tuple[dict[str, str], str | None, str | None]:
    if isinstance(value, Value):
        headers = value.headers
        data = value.data
    elif isinstance(value, Mapping):
        headers = value.get("headers")
        data = value.get("data")
    else:
        raise UnsupportedEnvelope(
            "invalid_value",
            origin=origin,
            field=field_name,
            promise_id=promise_id,
        )
    if headers is None:
        headers = {}
    if not isinstance(headers, Mapping):
        raise UnsupportedEnvelope(
            "invalid_headers",
            origin=origin,
            field=field_name,
            promise_id=promise_id,
        )
    normalized: dict[str, str] = {}
    for name, item in headers.items():
        if not isinstance(name, str) or not isinstance(item, str):
            raise UnsupportedEnvelope(
                "invalid_headers",
                origin=origin,
                field=field_name,
                promise_id=promise_id,
            )
        normalized[name] = item

    alias = normalized.get(KEY_ALIAS_HEADER)
    if alias is not None and not _validate_alias(alias):
        raise UnsupportedEnvelope(
            "invalid_key_alias",
            origin=origin,
            field=field_name,
            promise_id=promise_id,
        )

    error_kind: str | None = None
    for name, item in normalized.items():
        if name in (KEY_ALIAS_HEADER, ERROR_HEADER):
            if name == ERROR_HEADER:
                if item not in ERROR_KINDS:
                    raise UnsupportedEnvelope(
                        "forbidden_clear_metadata",
                        alias=alias,
                        origin=origin,
                        field=field_name,
                        promise_id=promise_id,
                    )
                error_kind = item
            continue
        raise UnsupportedEnvelope(
            "forbidden_clear_metadata",
            alias=alias,
            origin=origin,
            field=field_name,
            promise_id=promise_id,
        )
    return normalized, alias, error_kind


def open_protected_value(
    value: object,
    *,
    origin: str,
    promise_id: str,
    field_name: str,
    keyring: Mapping[str, KeyEntry],
    outcome: str | None = None,
    signal_binding: bytes | None = None,
) -> OpenedValue:
    """Open a protected Value, following the contract's failure order."""
    headers, alias, error_kind = _validated_headers(
        value,
        origin=origin,
        field_name=field_name,
        promise_id=promise_id,
    )
    if alias is None:
        raise UnsupportedEnvelope(
            "missing_key_alias",
            origin=origin,
            field=field_name,
            promise_id=promise_id,
        )
    if isinstance(value, Value):
        data = value.data
    else:
        data = value.get("data") if isinstance(value, Mapping) else None
    if not isinstance(data, str) or data == "":
        raise UnsupportedEnvelope(
            "missing_envelope",
            alias=alias,
            origin=origin,
            field=field_name,
            promise_id=promise_id,
        )
    if field_name == SIGNAL_FIELD:
        if signal_binding is None:
            raise UnsupportedEnvelope(
                "invalid_field",
                alias=alias,
                origin=origin,
                field=field_name,
                promise_id=promise_id,
            )
    elif field_name in PROMISE_FIELDS:
        if signal_binding is not None:
            raise UnsupportedEnvelope(
                "invalid_field",
                alias=alias,
                origin=origin,
                field=field_name,
                promise_id=promise_id,
            )
    else:
        raise UnsupportedEnvelope(
            "invalid_field",
            alias=alias,
            origin=origin,
            field=field_name,
            promise_id=promise_id,
        )
    if field_name == "param" and error_kind is not None:
        raise UnsupportedEnvelope(
            "forbidden_clear_metadata",
            alias=alias,
            origin=origin,
            field=field_name,
            promise_id=promise_id,
        )
    if outcome == "resolved" and error_kind is not None:
        raise UnsupportedEnvelope(
            "forbidden_clear_metadata",
            alias=alias,
            origin=origin,
            field=field_name,
            promise_id=promise_id,
        )
    if outcome == "rejected" and error_kind is None:
        raise UnsupportedEnvelope(
            "forbidden_clear_metadata",
            alias=alias,
            origin=origin,
            field=field_name,
            promise_id=promise_id,
        )

    envelope = _parse_envelope(
        data,
        alias=alias,
        origin=origin,
        field_name=field_name,
        promise_id=promise_id,
    )
    if envelope["v"] != ENVELOPE_VERSION:
        raise UnsupportedEnvelope(
            "unsupported_version",
            alias=alias,
            origin=origin,
            field=field_name,
            promise_id=promise_id,
        )
    if envelope["alg"] != ENVELOPE_ALGORITHM:
        raise UnsupportedEnvelope(
            "unsupported_algorithm",
            alias=alias,
            origin=origin,
            field=field_name,
            promise_id=promise_id,
        )
    entry = keyring.get(alias)
    if entry is None:
        raise KeyNotFound(
            "key_not_found",
            alias=alias,
            origin=origin,
            field=field_name,
            promise_id=promise_id,
        )
    nonce = _b64_decode(
        envelope["nonce"],
        "invalid_nonce",
        alias=alias,
        origin=origin,
        field_name=field_name,
        promise_id=promise_id,
    )
    ciphertext = _b64_decode(
        envelope["ciphertext"],
        "invalid_ciphertext",
        alias=alias,
        origin=origin,
        field_name=field_name,
        promise_id=promise_id,
    )
    tag = _b64_decode(
        envelope["tag"],
        "invalid_tag",
        alias=alias,
        origin=origin,
        field_name=field_name,
        promise_id=promise_id,
    )
    if len(nonce) != 12 or len(tag) != 16:
        raise UnsupportedEnvelope(
            "invalid_envelope",
            alias=alias,
            origin=origin,
            field=field_name,
            promise_id=promise_id,
        )
    aad = make_aad(
        alias=alias,
        version=envelope["v"],
        algorithm=envelope["alg"],
        origin=origin,
        promise_id=promise_id,
        field_name=field_name,
        signal_binding=signal_binding,
    )
    try:
        aesgcm = _aesgcm_class()
        plaintext = aesgcm(entry.encryption_key).decrypt(nonce, ciphertext + tag, aad)
    except ProtectionDependencyError:
        raise
    except Exception:
        raise AuthenticationFailed(
            "authentication_failed",
            alias=alias,
            origin=origin,
            field=field_name,
            promise_id=promise_id,
        ) from None
    return OpenedValue(
        alias=alias,
        envelope=envelope,
        plaintext=plaintext,
        aad=aad,
    )


def seal_protected_value(
    *,
    plaintext: bytes,
    origin: str,
    promise_id: str,
    field_name: str,
    alias: str,
    encryption_key: bytes,
    nonce: bytes,
    extra_headers: Mapping[str, str] | None = None,
    signal_binding: bytes | None = None,
) -> SealedValue:
    """Seal already-canonical plaintext for exact conformance checks."""
    if not _validate_alias(alias):
        raise UnsupportedEnvelope(
            "invalid_key_alias",
            alias=None,
            origin=origin,
            field=field_name,
            promise_id=promise_id,
        )
    if field_name == SIGNAL_FIELD:
        if signal_binding is None:
            raise UnsupportedEnvelope(
                "invalid_field",
                alias=alias,
                origin=origin,
                field=field_name,
                promise_id=promise_id,
            )
    elif field_name in PROMISE_FIELDS:
        if signal_binding is not None:
            raise UnsupportedEnvelope(
                "invalid_field",
                alias=alias,
                origin=origin,
                field=field_name,
                promise_id=promise_id,
            )
    else:
        raise UnsupportedEnvelope(
            "invalid_field",
            alias=alias,
            origin=origin,
            field=field_name,
            promise_id=promise_id,
        )
    if len(nonce) != 12:
        raise UnsupportedEnvelope(
            "invalid_envelope",
            alias=alias,
            origin=origin,
            field=field_name,
            promise_id=promise_id,
        )
    aad = make_aad(
        alias=alias,
        version=ENVELOPE_VERSION,
        algorithm=ENVELOPE_ALGORITHM,
        origin=origin,
        promise_id=promise_id,
        field_name=field_name,
        signal_binding=signal_binding,
    )
    aesgcm = _aesgcm_class()
    combined = aesgcm(encryption_key).encrypt(nonce, plaintext, aad)
    ciphertext, tag = combined[:-16], combined[-16:]
    envelope = {
        "v": ENVELOPE_VERSION,
        "alg": ENVELOPE_ALGORITHM,
        "nonce": _b64_encode(nonce),
        "ciphertext": _b64_encode(ciphertext),
        "tag": _b64_encode(tag),
    }
    headers = {KEY_ALIAS_HEADER: alias}
    if extra_headers:
        for name, value in extra_headers.items():
            if name == KEY_ALIAS_HEADER:
                if value != alias:
                    raise UnsupportedEnvelope(
                        "forbidden_clear_metadata",
                        alias=alias,
                        origin=origin,
                        field=field_name,
                        promise_id=promise_id,
                    )
                continue
            if name == ERROR_HEADER and value in ERROR_KINDS:
                if field_name == "param":
                    raise UnsupportedEnvelope(
                        "forbidden_clear_metadata",
                        alias=alias,
                        origin=origin,
                        field=field_name,
                        promise_id=promise_id,
                    )
                continue
            raise UnsupportedEnvelope(
                "forbidden_clear_metadata",
                alias=alias,
                origin=origin,
                field=field_name,
                promise_id=promise_id,
            )
        headers.update(extra_headers)
    return SealedValue(
        value=Value(headers=headers, data=_b64_encode(_envelope_bytes(envelope))),
        envelope=envelope,
        aad=aad,
    )


def _aesgcm_class() -> Any:
    try:
        from cryptography.hazmat.primitives.ciphers.aead import AESGCM
    except ImportError:
        raise ProtectionDependencyError() from None
    return AESGCM


def fingerprint_value(
    arguments: Any,
    *,
    alias: str,
    origin: str,
    fingerprint_key: bytes,
) -> str:
    """Compute the keyed fingerprint for a logical argument value."""
    try:
        canonical = canonical_encode(arguments)
    except (TypeError, ValueError, OverflowError, RecursionError):
        raise UnsupportedEnvelope(
            "invalid_plaintext", alias=alias, origin=origin
        ) from None
    message = b"".join(
        (
            b"DNF1",
            _u32(1),
            _field(_utf8(alias)),
            _field(_utf8(origin)),
            _field(canonical),
        )
    )
    mac = hmac.new(fingerprint_key, message, hashlib.sha256).digest()
    return f"v1.{alias}.{_b64_encode(mac)}"


def parse_fingerprint(
    value: object,
    *,
    origin: str,
    keyring: Mapping[str, KeyEntry],
) -> tuple[str, bytes]:
    """Parse a keyed fingerprint and resolve its key alias."""

    alias, mac = _split_fingerprint(value, origin=origin)
    if alias not in keyring:
        raise KeyNotFound("key_not_found", alias=alias, origin=origin)
    return alias, mac


def _split_fingerprint(value: object, *, origin: str) -> tuple[str, bytes]:
    def invalid() -> UnsupportedEnvelope:
        return UnsupportedEnvelope("invalid_fingerprint", origin=origin)

    if not isinstance(value, str) or not value.startswith("v1."):
        raise invalid()
    separator = value.rfind(".")
    if separator <= 3:
        raise invalid()
    alias = value[3:separator]
    if not _validate_alias(alias):
        raise invalid()
    mac = _b64_decode(value[separator + 1 :], "invalid_fingerprint", origin=origin)
    if len(mac) != 32:
        raise invalid()
    return alias, mac


def verify_fingerprint(
    value: object,
    arguments: Any,
    *,
    origin: str,
    keyring: Mapping[str, KeyEntry],
) -> bool:
    """Verify a keyed fingerprint in constant time."""
    alias, expected = parse_fingerprint(value, origin=origin, keyring=keyring)
    entry = keyring[alias]
    actual = fingerprint_value(
        arguments,
        alias=alias,
        origin=origin,
        fingerprint_key=entry.fingerprint_key,
    )
    _, actual_mac = parse_fingerprint(actual, origin=origin, keyring=keyring)
    return hmac.compare_digest(expected, actual_mac)


def _valid_tag_value(name: str, value: str) -> bool:
    if name in {
        "workflow:invoke",
        "workflow:fn",
        "workflow:origin",
        "workflow:parent",
        "workflow:run",
        "workflow:branch",
        "workflow:prefix",
        "workflow:schedule",
        "workflow:version",
    }:
        return bool(value) and not any(ord(char) < 0x20 for char in value)
    if name == "workflow:target":
        if not value or "@" in value or any(ord(char) < 0x20 for char in value):
            return False
        try:
            parsed = urlsplit(value)
        except ValueError:
            return False
        return not (
            parsed.username is not None
            or parsed.password is not None
            or parsed.query
            or parsed.fragment
        )
    if name == "workflow:fn-version":
        return _FUNCTION_VERSION.fullmatch(value) is not None
    if name == "workflow:timer" or name == "workflow:external":
        return value == "true"
    if name == "workflow:delay":
        return re.fullmatch(r"[0-9]+", value) is not None
    if name == "workflow:scope":
        return value in ("local", "global")
    if name == "workflow:marker":
        return value == "inflight"
    if name == "workflow:compensation":
        return value == "true"
    if name == "workflow:compensation-action":
        length = _utf8_tag_length(value)
        return 1 <= length <= 256 and not _has_control_character(value)
    if name == "workflow:compensation-idempotent":
        return value in ("true", "false")
    if name == "workflow:compensation-retry":
        return _valid_compensation_retry(value)
    return False


def _utf8_tag_length(value: str) -> int:
    try:
        return len(value.encode("utf-8"))
    except UnicodeEncodeError:
        return -1


def _has_control_character(value: str) -> bool:
    for char in value:
        code = ord(char)
        if code < 0x20 or 0x7F <= code <= 0x9F:
            return True
    return False


def _valid_compensation_retry(value: str) -> bool:
    length = _utf8_tag_length(value)
    if length < 0 or length > 256:
        return False
    try:
        parsed = json.loads(value)
    except (TypeError, ValueError):
        return False
    if not isinstance(parsed, dict):
        return False
    expected = {
        "maxAttempts",
        "baseDelayMs",
        "maxDelayMs",
        "multiplier",
        "jitter",
    }
    if set(parsed) != expected:
        return False

    max_attempts = parsed["maxAttempts"]
    valid_attempts = max_attempts == "infinity" or (
        not isinstance(max_attempts, bool)
        and isinstance(max_attempts, int)
        and 1 <= max_attempts <= _MAX_SAFE_INTEGER
    )
    if not valid_attempts:
        return False

    def valid_delay(delay: object) -> bool:
        return (
            not isinstance(delay, bool)
            and isinstance(delay, int)
            and 0 <= delay <= _MAX_SAFE_INTEGER
        )

    if not valid_delay(parsed["baseDelayMs"]) or not valid_delay(parsed["maxDelayMs"]):
        return False
    multiplier = parsed["multiplier"]
    if isinstance(multiplier, bool) or not isinstance(multiplier, (int, float)):
        return False
    try:
        finite = math.isfinite(multiplier)
    except OverflowError:
        return False
    if not finite or multiplier < 1:
        return False
    return isinstance(parsed["jitter"], bool)


def validate_tags(
    tags: Mapping[str, str] | None,
    *,
    origin: str,
    keyring: Mapping[str, KeyEntry],
) -> None:
    """Reject application metadata outside the protected allowlist."""
    if tags is None:
        return
    if not isinstance(tags, Mapping):
        raise UnsupportedEnvelope("forbidden_clear_metadata", origin=origin)
    for name, value in tags.items():
        if not isinstance(name, str) or not isinstance(value, str):
            raise UnsupportedEnvelope("forbidden_clear_metadata", origin=origin)
        if name not in ALLOWED_TAGS:
            raise UnsupportedEnvelope("forbidden_clear_metadata", origin=origin)
        if name == "workflow:args":
            parse_fingerprint(value, origin=origin, keyring=keyring)
            continue
        if not _valid_tag_value(name, value):
            raise UnsupportedEnvelope("forbidden_clear_metadata", origin=origin)


def redact_value(
    value: object,
    *,
    field_name: str | None = None,
    field: str | None = None,
) -> dict[str, Any]:
    """Return a redacted summary without exposing decoded application data."""
    if field is None:
        field = field_name
    generic = {"redacted": True, "reason": "protected"}
    try:
        if isinstance(value, Value):
            headers = value.headers
            data = value.data
        elif isinstance(value, Mapping):
            headers = value.get("headers")
            data = value.get("data")
        else:
            return generic
        if not isinstance(headers, Mapping) or not isinstance(data, str):
            return generic
        alias = headers.get(KEY_ALIAS_HEADER)
        if not _validate_alias(alias):
            return generic
        envelope = _parse_envelope(
            data,
            alias=alias,
            origin="",
            field_name=field or "value",
            promise_id="",
        )
        return {
            "redacted": True,
            "keyAlias": alias,
            "envelopeVersion": envelope["v"],
            "algorithm": envelope["alg"],
            "field": field,
            "encodedBytes": len(data),
        }
    except Exception:
        return generic


def restore_receipt(
    origin: str,
    entries: Iterable[
        tuple[str, object] | tuple[str, object, Mapping[str, str] | None]
    ],
    tags: Iterable[Mapping[str, str] | None] | Mapping[str, str] | None = None,
) -> dict[str, Any]:
    """Build a restore receipt from ``(field, Value)`` entries and their tags.

    ``entries`` may also carry a third item with the promise tags. ``tags``
    accepts one tag mapping or an iterable of mappings, which lets a restore
    scan retained ``workflow:args`` fingerprints as well as Value headers.
    """
    aliases: dict[str, dict[str, set[Any]]] = {}
    fields: set[str] = set()
    tag_sets: list[Mapping[str, str] | None] = []
    if isinstance(tags, Mapping):
        tag_sets.append(tags)
    elif tags is not None:
        tag_sets.extend(tags)
    for entry in entries:
        if len(entry) == 3:
            field_name, value, entry_tags = entry
            if entry_tags is not None:
                tag_sets.append(entry_tags)
        else:
            field_name, value = entry
        if field_name not in ("param", "value"):
            raise UnsupportedEnvelope("invalid_field", origin=origin, field=field_name)
        if isinstance(value, Value):
            headers = value.headers
            data = value.data
        elif isinstance(value, Mapping):
            headers = value.get("headers")
            data = value.get("data")
        else:
            headers = None
            data = None
        alias = headers.get(KEY_ALIAS_HEADER) if isinstance(headers, Mapping) else None
        if not _validate_alias(alias) or not isinstance(data, str):
            raise UnsupportedEnvelope(
                "missing_key_alias", origin=origin, field=field_name
            )
        envelope = _parse_envelope(
            data,
            alias=alias,
            origin=origin,
            field_name=field_name,
            promise_id="",
        )
        bucket = aliases.setdefault(
            alias,
            {"versions": set(), "algorithms": set(), "purposes": set()},
        )
        bucket["versions"].add(envelope["v"])
        bucket["algorithms"].add(envelope["alg"])
        bucket["purposes"].update(("decrypt", "fingerprint"))
        fields.add(field_name)
    for tag_set in tag_sets:
        if tag_set is None:
            continue
        if not isinstance(tag_set, Mapping):
            raise UnsupportedEnvelope("forbidden_clear_metadata", origin=origin)
        fingerprint = tag_set.get("workflow:args")
        if fingerprint is None:
            continue
        alias, _ = _split_fingerprint(fingerprint, origin=origin)
        bucket = aliases.setdefault(
            alias,
            {"versions": set(), "algorithms": set(), "purposes": set()},
        )
        bucket["purposes"].add("fingerprint")
    return {
        "format": "durable-nats-protection-restore/v1",
        "origin": origin,
        "requiredKeys": [
            {
                "alias": alias,
                "purposes": sorted(aliases[alias]["purposes"]),
                "envelopeVersions": sorted(aliases[alias]["versions"]),
                "algorithms": sorted(aliases[alias]["algorithms"]),
            }
            for alias in sorted(aliases)
        ],
        "fields": sorted(fields),
        "oldKeysReadOnly": True,
    }
